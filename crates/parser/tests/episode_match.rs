// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Episode matching of anime releases onto tracker entries. Every title
//! here is made up; entry ids are small numbers.

use domain::episode::Season;
use parser::anime::{self, AnimeRelease, Kind};
use parser::episode_match::{
    Chain, ChainSeason, Confidence, Coverage, EntryKind, EpisodeMatch, ExtraKind, Listing,
    PACK_BYTES_PER_EPISODE, Reason, Target, match_listed, match_release,
};
use parser::manga::{Confidence as Parsed, Number, NumberRange, Parsed as NumberParsed};

fn series(id: u32, episodes: Option<u32>) -> Target<u32> {
    Target {
        id,
        kind: EntryKind::Series,
        episodes,
    }
}

fn extra_entry(id: u32, kind: EntryKind, episodes: Option<u32>) -> Target<u32> {
    Target { id, kind, episodes }
}

/// A chain from `(id, count, final)` triples, not cut.
fn chain(seasons: &[(u32, Option<u32>, bool)]) -> Chain<u32> {
    Chain {
        seasons: seasons
            .iter()
            .map(|&(id, episodes, final_count)| ChainSeason {
                id,
                episodes,
                final_count,
            })
            .collect(),
        cut_before: false,
    }
}

/// Two finished seasons of 24 and 12, ids 1 and 2.
fn two_seasons() -> Chain<u32> {
    chain(&[(1, Some(24), true), (2, Some(12), true)])
}

fn run(name: &str, target: &Target<u32>, chain: &Chain<u32>) -> EpisodeMatch<u32> {
    match_release(&anime::parse(name), target, chain)
}

/// Every reading's spans as `(entry, season, "range")`.
fn spans(m: &EpisodeMatch<u32>) -> Vec<Vec<(u32, Option<u32>, String)>> {
    m.readings()
        .iter()
        .map(|c| match c {
            Coverage::Episodes(spans) => spans
                .iter()
                .map(|s| (s.entry, s.season.map(Season::get), s.episodes.to_string()))
                .collect(),
            Coverage::Extra(_) => panic!("an extra: {c:?}"),
        })
        .collect()
}

fn one(entry: u32, season: Option<u32>, range: &str) -> Vec<Vec<(u32, Option<u32>, String)>> {
    vec![vec![(entry, season, range.to_owned())]]
}

/// The single reading's extra as `(entry, kind, "range")`.
fn extra(m: &EpisodeMatch<u32>) -> (u32, ExtraKind, Option<String>) {
    match m.readings() {
        [Coverage::Extra(e)] => (e.entry, e.kind, e.episodes.map(|r| r.to_string())),
        other => panic!("not one extra: {other:?}"),
    }
}

fn has(m: &EpisodeMatch<u32>, reason: Reason) -> bool {
    m.reasons().contains(&reason)
}

#[test]
fn a_single_season_show_matches_exactly() {
    let m = run(
        "[Group A] Example Anime - 05 [1080p].mkv",
        &series(1, Some(12)),
        &chain(&[(1, Some(12), true)]),
    );
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(spans(&m), one(1, Some(1), "5"));
    assert!(m.reasons().is_empty(), "{m:?}");
}

#[test]
fn episode_26_of_a_two_cour_show_is_the_sequels_first() {
    let c = chain(&[(1, Some(25), true), (2, Some(25), true)]);
    let m = run("Example Anime - 26", &series(1, Some(25)), &c);
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "1"));
    assert!(has(&m, Reason::MappedAcrossChain));
    // The same from the sequel's own page: only the absolute reading
    // fits, since 26 is past its 25.
    let m = run("Example Anime - 26", &series(2, Some(25)), &c);
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "1"));
}

#[test]
fn a_small_number_on_a_later_season_is_ambiguous() {
    let m = run("Example Anime - 05", &series(2, Some(12)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Ambiguous, "{m:?}");
    assert_eq!(
        spans(&m),
        vec![
            vec![(2, Some(2), "5".to_owned())],
            vec![(1, Some(1), "5".to_owned())]
        ]
    );
    assert!(has(&m, Reason::RelativeOrAbsolute));
    assert_eq!(m.best(), m.readings().first());
}

#[test]
fn a_season_marker_picks_the_seasons_entry() {
    let m = run(
        "Example Anime S2 - 03",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "3"));
    let m = run("Example Anime S01E07", &series(1, Some(24)), &two_seasons());
    assert_eq!(spans(&m), one(1, Some(1), "7"));
    assert_eq!(m.confidence(), Confidence::Exact);
}

#[test]
fn a_season_with_an_absolute_number_inside_it_is_likely() {
    let m = run(
        "Example Anime S2 - 27",
        &series(2, Some(12)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "3"));
    assert!(has(&m, Reason::SeasonWithAbsoluteNumber));
    assert!(!has(&m, Reason::MappedAcrossChain));
}

#[test]
fn a_season_number_past_its_count_and_outside_it_does_not_match() {
    // 15 is past season 2's 12, and as an absolute number it falls in
    // season 1.
    let m = run(
        "Example Anime S2 - 15",
        &series(2, Some(12)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    assert!(has(&m, Reason::PastTotal));
}

#[test]
fn a_season_range_over_its_count_is_cut() {
    let m = run(
        "Example Anime S2 - 10-14",
        &series(2, Some(12)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "10-12"));
    assert!(has(&m, Reason::ClampedToTotal));
}

#[test]
fn a_season_not_on_the_chain_does_not_match() {
    let m = run(
        "Example Anime S3 - 01",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::SeasonNotInChain));
}

#[test]
fn a_season_without_a_chain_is_unchecked() {
    let m = run(
        "Example Anime S2 - 03",
        &series(7, Some(12)),
        &Chain::unknown(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(7, Some(2), "3"));
    assert!(has(&m, Reason::SeasonNotChecked));
}

#[test]
fn a_batch_spanning_seasons_is_split() {
    let m = run(
        "[Group A] Example Anime - 01-36 [Batch]",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(
        spans(&m),
        vec![vec![
            (1, Some(1), "1-24".to_owned()),
            (2, Some(2), "1-12".to_owned())
        ]]
    );
    assert!(has(&m, Reason::SpansSeasons));
}

#[test]
fn a_batch_past_every_season_is_cut_at_the_last() {
    let m = run(
        "Example Anime - 20-40",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(
        spans(&m),
        vec![vec![
            (1, Some(1), "20-24".to_owned()),
            (2, Some(2), "1-12".to_owned())
        ]]
    );
    assert!(has(&m, Reason::ClampedToTotal));
}

#[test]
fn a_number_past_every_season_does_not_match() {
    let m = run("Example Anime - 37", &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    assert_eq!(m.readings(), &[]);
    assert!(has(&m, Reason::PastTotal));
    assert_eq!(m.best(), None);
}

#[test]
fn an_airing_season_takes_later_numbers_up_to_its_planned_count() {
    let c = chain(&[(1, Some(24), true), (2, Some(12), false)]);
    let m = run("Example Anime - 30", &series(2, Some(12)), &c);
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(2, Some(2), "6"));
    assert!(has(&m, Reason::CountNotFinal));
    // Past the planned 12: never matched.
    let m = run("Example Anime - 40", &series(2, Some(12)), &c);
    assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    // A batch into it is cut at the planned count.
    let m = run("Example Anime - 01-40", &series(1, Some(24)), &c);
    assert_eq!(
        spans(&m),
        vec![vec![
            (1, Some(1), "1-24".to_owned()),
            (2, Some(2), "1-12".to_owned())
        ]]
    );
    assert!(has(&m, Reason::ClampedToTotal));
}

#[test]
fn an_unknown_total_lets_any_number_through_as_likely() {
    let c = chain(&[(1, None, false)]);
    let m = run("Example Anime - 150", &series(1, None), &c);
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(1, Some(1), "150"));
    assert!(has(&m, Reason::TotalUnknown));
    let m = run("Example Anime - 150", &series(1, None), &Chain::unknown());
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(1, None, "150"));
    assert!(has(&m, Reason::ChainUnknown));
}

#[test]
fn a_chain_cut_before_its_start_keeps_the_targets_numbers() {
    let mut c = two_seasons();
    c.cut_before = true;
    let m = run("Example Anime - 05", &series(2, Some(12)), &c);
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(2, None, "5"));
    assert!(has(&m, Reason::ChainUnknown));
    assert_eq!(c.map_absolute(5), None);
    assert_eq!(c.to_absolute(&2, 5), None);
    let m = run("Example Anime - 13", &series(2, Some(12)), &c);
    assert_eq!(m.confidence(), Confidence::NoMatch);
}

#[test]
fn specials_ovas_and_films_never_match_regular_episodes() {
    let s = series(1, Some(24));
    for name in [
        "Example Anime OVA - 02",
        "Example Anime - SP1",
        "Example Anime the Movie [1080p]",
        "Example Anime S00E03",
    ] {
        let m = run(name, &s, &two_seasons());
        assert_eq!(m.confidence(), Confidence::NoMatch, "{name}: {m:?}");
        assert!(has(&m, Reason::ExtraKind), "{name}: {m:?}");
    }
}

#[test]
fn extras_match_an_entry_of_their_kind() {
    let ova = extra_entry(90, EntryKind::Ova, Some(2));
    let m = run("Example Anime OVA - 02", &ova, &Chain::unknown());
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(extra(&m), (90, ExtraKind::Ova, Some("2".to_owned())));
    let m = run("Example Anime OVA - 03", &ova, &Chain::unknown());
    assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    assert!(has(&m, Reason::PastTotal));
    let m = run("Example Anime - OVA 01-03", &ova, &Chain::unknown());
    assert_eq!(extra(&m), (90, ExtraKind::Ova, Some("1-2".to_owned())));
    assert!(has(&m, Reason::ClampedToTotal));

    let film = extra_entry(91, EntryKind::Movie, Some(1));
    let m = run("Example Anime the Movie [1080p]", &film, &Chain::unknown());
    assert_eq!(extra(&m), (91, ExtraKind::Movie, None));

    let special = extra_entry(92, EntryKind::Special, None);
    let m = run("Example Anime S00E03", &special, &Chain::unknown());
    assert_eq!(extra(&m), (92, ExtraKind::Special, Some("3".to_owned())));
    assert!(has(&m, Reason::TotalUnknown));
}

#[test]
fn a_regular_release_of_an_extras_entry_is_likely() {
    let ova = extra_entry(90, EntryKind::Ova, Some(2));
    let m = run("Example Anime - 02", &ova, &two_seasons());
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(spans(&m), one(90, None, "2"));
    assert!(has(&m, Reason::UnmarkedKind));
}

#[test]
fn creditless_openings_and_previews_are_not_episodes() {
    let m = run(
        "Example Anime - NCOP1",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    assert!(has(&m, Reason::NotAnEpisode));
}

#[test]
fn a_decimal_episode_is_an_interstitial_special() {
    let m = run("Example Anime - 12.5", &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(
        extra(&m),
        (1, ExtraKind::Interstitial, Some("12.5".to_owned()))
    );
    assert!(has(&m, Reason::Decimal));
    // Absolute: 24.5 sits after the first season's last episode, 30.5
    // in the second season.
    let m = run("Example Anime - 30.5", &series(1, Some(24)), &two_seasons());
    assert_eq!(
        extra(&m),
        (2, ExtraKind::Interstitial, Some("6.5".to_owned()))
    );
    let m = run("Example Anime - 0.5", &series(1, Some(24)), &two_seasons());
    assert_eq!(
        extra(&m),
        (1, ExtraKind::Interstitial, Some("0.5".to_owned()))
    );
}

#[test]
fn a_decimal_range_does_not_match() {
    let release = AnimeRelease {
        episodes: Some(parsed(n(12, 500), n(13, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::DecimalRange));
}

#[test]
fn episode_zero_is_a_prologue() {
    let m = run("Example Anime - 00", &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(extra(&m), (1, ExtraKind::Prologue, Some("0".to_owned())));
    assert!(has(&m, Reason::EpisodeZero));
    // A range from 0 covers the regular episodes from 1.
    let release = AnimeRelease {
        episodes: Some(parsed(n(0, 0), n(12, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(spans(&m), one(1, Some(1), "1-12"));
    assert!(has(&m, Reason::EpisodeZero));
    assert_eq!(m.confidence(), Confidence::Likely);
}

#[test]
fn a_higher_version_replaces_the_same_coverage() {
    let s = series(1, Some(24));
    let c = two_seasons();
    let v1 = run("Example Anime - 03 [1080p]", &s, &c);
    let v2 = run("Example Anime - 03v2 [1080p]", &s, &c);
    assert_eq!((v1.version(), v2.version()), (1, 2));
    assert!(v2.replaces(&v1));
    assert!(!v1.replaces(&v2));
    assert!(!v2.replaces(&v2));
    let other = run("Example Anime - 04v2", &s, &c);
    assert!(!other.replaces(&v1));
    // Nothing replaces what does not match.
    let none_v1 = run("Example Anime - 40", &s, &c);
    let none_v2 = run("Example Anime - 40v2", &s, &c);
    assert!(!none_v2.replaces(&none_v1));
}

#[test]
fn a_batch_with_no_numbers_covers_whole_seasons() {
    let m = run(
        "Example Anime S1-S2 Complete",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert_eq!(
        spans(&m),
        vec![vec![
            (1, Some(1), "1-24".to_owned()),
            (2, Some(2), "1-12".to_owned())
        ]]
    );
    assert!(has(&m, Reason::WholeSeasons));
    let m = run(
        "[Group A] Example Anime Complete Batch [1080p]",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(spans(&m), one(1, Some(1), "1-24"));
    assert!(has(&m, Reason::WholeEntryAssumed));
    let m = run(
        "[Group A] Example Anime Complete Batch [1080p]",
        &series(1, None),
        &Chain::unknown(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::TotalUnknown));
    let m = run(
        "Example Anime [1080p]",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::NoNumber));
}

#[test]
fn a_whole_season_batch_skips_seasons_with_no_count() {
    let c = chain(&[(1, Some(24), true), (2, None, false), (3, Some(10), false)]);
    let release = AnimeRelease {
        season: Some(season(1, 5)),
        batch: true,
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &c);
    assert_eq!(
        spans(&m),
        vec![vec![
            (1, Some(1), "1-24".to_owned()),
            (3, Some(3), "1-10".to_owned())
        ]]
    );
    assert!(has(&m, Reason::TotalUnknown));
    assert!(has(&m, Reason::CountNotFinal));
    assert!(has(&m, Reason::SeasonsPastChain));
    assert_eq!(m.confidence(), Confidence::Likely);
}

#[test]
fn a_season_range_with_absolute_numbers_is_split() {
    let release = AnimeRelease {
        season: Some(season(1, 2)),
        episodes: Some(parsed(n(1, 0), n(36, 0))),
        batch: true,
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert_eq!(spans(&m).first().map(Vec::len), Some(2));
    // Seasons 2 to 3 named, but 1-36 lies in seasons 1 and 2.
    let release = AnimeRelease {
        season: Some(season(2, 3)),
        ..release
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert!(has(&m, Reason::SeasonsDisagree), "{m:?}");
    assert_eq!(m.confidence(), Confidence::Likely);
    // No chain: a season range cannot be placed.
    let m = match_release(&release, &series(1, Some(24)), &Chain::unknown());
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::SeasonNotChecked));
}

#[test]
fn a_guessed_number_or_a_part_caps_at_likely() {
    let release = AnimeRelease {
        episodes: Some(NumberParsed {
            range: NumberRange::single(n(5, 0)),
            confidence: Parsed::Low,
        }),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Likely);
    assert!(has(&m, Reason::GuessedNumber));
    let m = run(
        "Example Anime Part 2 - 03",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
    assert!(has(&m, Reason::PartMarker));
}

#[test]
fn an_ona_marker_is_regular_but_likely() {
    let release = AnimeRelease {
        kind: Kind::Ona,
        episodes: Some(parsed(n(3, 0), n(3, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(spans(&m), one(1, Some(1), "3"));
    assert_eq!(m.confidence(), Confidence::Likely);
    assert!(has(&m, Reason::OnaMarker));
}

#[test]
fn huge_numbers_never_wrap() {
    let release = AnimeRelease {
        episodes: Some(parsed(n(u32::MAX, 0), n(u32::MAX, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, None), &Chain::unknown());
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::OutOfRange));
    let release = AnimeRelease {
        season: Some(season(u32::MAX, u32::MAX)),
        episodes: Some(parsed(n(1, 0), n(1, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::NoMatch);
}

fn n(whole: u32, thousandths: u16) -> Number {
    Number { whole, thousandths }
}

fn parsed(start: Number, end: Number) -> NumberParsed {
    NumberParsed {
        range: NumberRange { start, end },
        confidence: Parsed::High,
    }
}

fn season(start: u32, end: u32) -> anime::Season {
    anime::Season {
        start,
        end,
        confidence: Parsed::High,
    }
}

mod properties {
    use proptest::prelude::*;

    use super::*;

    /// Finished seasons of 1 to 40 episodes, ids 1 on.
    fn finished(counts: &[u32]) -> Chain<u32> {
        let seasons: Vec<_> = counts
            .iter()
            .zip(1u32..)
            .map(|(&count, id)| (id, Some(count), true))
            .collect();
        chain(&seasons)
    }

    fn absolute(number: u32) -> AnimeRelease {
        AnimeRelease {
            episodes: Some(parsed(n(number, 0), n(number, 0))),
            ..AnimeRelease::default()
        }
    }

    /// The single span of an exact or likely single episode.
    fn only(m: &EpisodeMatch<u32>) -> Option<(u32, u32, u32)> {
        match m.readings() {
            [Coverage::Episodes(spans)] => match spans.as_slice() {
                [s] => Some((
                    s.entry,
                    s.season.map_or(0, Season::get),
                    s.episodes.start().number().floor(),
                )),
                _ => None,
            },
            _ => None,
        }
    }

    proptest! {
        #[test]
        fn absolute_to_season_and_back_is_the_identity(
            counts in proptest::collection::vec(1u32..40, 1..6),
            pick in 1u32..240,
        ) {
            let c = finished(&counts);
            let sum: u32 = counts.iter().sum();
            let number = 1 + pick % sum;
            let m = match_release(&absolute(number), &series(1, Some(counts[0])), &c);
            prop_assert_eq!(m.confidence(), Confidence::Exact);
            let (entry, _, episode) = only(&m).expect("one span");
            prop_assert_eq!(c.to_absolute(&entry, episode), Some(number));
            prop_assert_eq!(c.map_absolute(number), Some((entry, episode)));
        }

        #[test]
        fn mapping_is_monotonic(
            counts in proptest::collection::vec(1u32..40, 1..6),
            a in 1u32..240,
            b in 1u32..240,
        ) {
            let c = finished(&counts);
            let (lo, hi) = (a.min(b), a.max(b));
            let target = series(1, Some(counts[0]));
            let ma = only(&match_release(&absolute(lo), &target, &c));
            let mb = only(&match_release(&absolute(hi), &target, &c));
            if let (Some((_, sa, ea)), Some((_, sb, eb))) = (ma, mb) {
                prop_assert!((sa, ea) <= (sb, eb));
                prop_assert_eq!(lo == hi, (sa, ea) == (sb, eb));
            }
            // Past every season, nothing maps, and nothing before it is
            // lost.
            prop_assert!(mb.is_none() || ma.is_some());
        }

        /// The same bound where it matters most: regular releases on a
        /// season of an uncut chain of several seasons, finished or
        /// airing, so ranges split over seasons and both readings of a
        /// later season are drawn, not only the rare cases above.
        #[test]
        fn a_split_or_ambiguous_reading_stays_inside_every_total(
            seasons in proptest::collection::vec(
                (proptest::option::of(1u32..30), prop_oneof![3 => Just(true), 1 => Just(false)]),
                2..5),
            pick in 0usize..5,
            target_total in proptest::option::of(1u32..30),
            season_range in proptest::option::of((1u32..5, 0u32..2)),
            start in 1u32..80,
            len in 0u32..40,
            part in proptest::option::of(1u32..4),
        ) {
            let c = chain(
                &seasons
                    .iter()
                    .zip(1u32..)
                    .map(|(&(count, fin), id)| (id, count, fin))
                    .collect::<Vec<_>>(),
            );
            let id = u32::try_from(pick % seasons.len()).unwrap() + 1;
            let target = series(id, target_total);
            let release = AnimeRelease {
                season: season_range.map(|(s, extra)| season(s, s + extra)),
                episodes: Some(parsed(n(start, 0), n(start + len, 0))),
                part,
                ..AnimeRelease::default()
            };
            let m = match_release(&release, &target, &c);
            let bound = |entry: u32| -> Option<u32> {
                let on_chain = c.seasons.iter().find(|s| s.id == entry).and_then(|s| s.episodes);
                if entry == target.id {
                    return match (target.episodes, on_chain) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
                on_chain
            };
            if m.readings().len() >= 2 {
                prop_assert_eq!(m.confidence(), Confidence::Ambiguous);
            }
            for reading in m.readings() {
                let Coverage::Episodes(spans) = reading else {
                    prop_assert!(false, "an extra from a regular release: {:?}", reading);
                    unreachable!();
                };
                prop_assert!(!spans.is_empty());
                let mut previous: Option<usize> = None;
                for s in spans {
                    let at = c.seasons.iter().position(|x| x.id == s.entry).expect("on the chain");
                    // In chain order, each entry once.
                    prop_assert!(previous.is_none_or(|p| p < at));
                    previous = Some(at);
                    prop_assert!(s.episodes.start().number().floor() >= 1);
                    if let Some(total) = bound(s.entry) {
                        prop_assert!(
                            s.episodes.end().number().floor() <= total,
                            "{:?} past {} in {:?}", s, total, m
                        );
                    }
                }
            }
        }

        #[test]
        fn nothing_matches_past_a_known_total(
            seasons in proptest::collection::vec(
                (proptest::option::of(0u32..30), any::<bool>()), 0..5),
            cut_before in any::<bool>(),
            pick in 0usize..6,
            target_total in proptest::option::of(0u32..30),
            season_range in proptest::option::of((0u32..6, 0u32..3)),
            start in 0u32..80,
            len in 0u32..40,
            decimal in prop_oneof![Just(0u16), Just(500u16)],
            kind in prop_oneof![
                Just(Kind::Regular), Just(Kind::Special), Just(Kind::Ova),
                Just(Kind::Movie), Just(Kind::Ona), Just(Kind::CreditlessOpening),
            ],
            target_kind in prop_oneof![
                Just(EntryKind::Series), Just(EntryKind::Special),
                Just(EntryKind::Ova), Just(EntryKind::Movie),
            ],
            batch in any::<bool>(),
            numbered in any::<bool>(),
        ) {
            let mut c = chain(
                &seasons
                    .iter()
                    .zip(1u32..)
                    .map(|(&(count, fin), id)| (id, count, fin))
                    .collect::<Vec<_>>(),
            );
            c.cut_before = cut_before;
            let id = u32::try_from(pick).unwrap() + 1;
            let target = Target { id, kind: target_kind, episodes: target_total };
            let release = AnimeRelease {
                season: season_range.map(|(s, extra)| season(s, s + extra)),
                episodes: numbered.then(|| parsed(n(start, decimal), n(start + len, decimal))),
                kind,
                batch,
                ..AnimeRelease::default()
            };
            let m = match_release(&release, &target, &c);
            let total_of = |entry: u32| -> Option<u32> {
                let known = |t: Option<u32>| t.filter(|n| *n > 0);
                if entry == target.id {
                    // The target's own count and its chain count, when
                    // it is on the chain, both bound it.
                    let on_chain = c.seasons.iter().find(|s| s.id == entry).and_then(|s| known(s.episodes));
                    return match (known(target.episodes), on_chain) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
                c.seasons.iter().find(|s| s.id == entry).and_then(|s| known(s.episodes))
            };
            match m.confidence() {
                Confidence::NoMatch => prop_assert!(m.readings().is_empty()),
                Confidence::Ambiguous => prop_assert!(m.readings().len() >= 2),
                Confidence::Likely | Confidence::Exact => prop_assert_eq!(m.readings().len(), 1),
            }
            for reading in m.readings() {
                match reading {
                    Coverage::Episodes(spans) => {
                        prop_assert!(kind == Kind::Regular || kind == Kind::Ona);
                        prop_assert!(!numbered || decimal == 0);
                        prop_assert!(!spans.is_empty());
                        for s in spans {
                            prop_assert!(s.episodes.start().number().floor() >= 1);
                            prop_assert_eq!(s.episodes.start().number().thousandths() % 1000, 0);
                            if let Some(total) = total_of(s.entry) {
                                prop_assert!(
                                    s.episodes.end().number().floor() <= total,
                                    "{:?} past {}", s, total
                                );
                            }
                        }
                    }
                    Coverage::Extra(e) => {
                        if let (Some(r), Some(total)) = (e.episodes, total_of(e.entry))
                            && matches!(e.kind, ExtraKind::Special | ExtraKind::Ova | ExtraKind::Movie | ExtraKind::Recap)
                        {
                            prop_assert!(r.end().number().floor() <= total);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_count_of_zero_is_unknown() {
    let m = run(
        "Example Anime - 05",
        &series(1, None),
        &chain(&[(1, Some(0), true)]),
    );
    assert_eq!(spans(&m), one(1, Some(1), "5"));
    assert!(has(&m, Reason::TotalUnknown));
    let m = run("Example Anime - 05", &series(1, Some(0)), &Chain::unknown());
    assert_eq!(spans(&m), one(1, None, "5"));
    assert!(has(&m, Reason::TotalUnknown));
}

#[test]
fn a_number_past_the_targets_total_says_so() {
    let m = run(
        "Example Anime - 13",
        &series(1, Some(12)),
        &Chain::unknown(),
    );
    assert_eq!(m.reasons(), &[Reason::ChainUnknown, Reason::PastTotal]);
}

#[test]
fn part_one_is_no_part_marker() {
    let release = AnimeRelease {
        part: Some(1),
        episodes: Some(parsed(n(3, 0), n(3, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
    assert!(!has(&m, Reason::PartMarker));
}

#[test]
fn a_range_with_a_decimal_end_does_not_match() {
    let release = AnimeRelease {
        episodes: Some(parsed(n(12, 0), n(12, 500))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert!(has(&m, Reason::DecimalRange), "{m:?}");
}

#[test]
fn a_season_marker_on_another_entry_is_mapped_across() {
    let m = run(
        "Example Anime S2 - 03",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert!(has(&m, Reason::MappedAcrossChain));
    let m = run(
        "Example Anime S2 - 03",
        &series(2, Some(12)),
        &two_seasons(),
    );
    assert_eq!(m.reasons(), &[]);
    // From the first season's page, an absolute number in season 2 is
    // on another entry too.
    let m = run(
        "Example Anime S2 - 27",
        &series(1, Some(24)),
        &two_seasons(),
    );
    assert!(has(&m, Reason::MappedAcrossChain));
    assert!(has(&m, Reason::SeasonWithAbsoluteNumber));
}

#[test]
fn a_season_range_starting_at_its_last_episode_is_cut_to_it() {
    let m = run(
        "Example Anime S2 - 12-14",
        &series(2, Some(12)),
        &two_seasons(),
    );
    assert_eq!(spans(&m), one(2, Some(2), "12"));
    assert!(has(&m, Reason::ClampedToTotal));
}

#[test]
fn a_one_season_batch_covers_only_that_season() {
    let c = chain(&[
        (1, Some(12), true),
        (2, Some(12), true),
        (3, Some(12), true),
    ]);
    let release = AnimeRelease {
        season: Some(season(2, 2)),
        batch: true,
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(12)), &c);
    assert_eq!(spans(&m), one(2, Some(2), "1-12"));
    assert!(!has(&m, Reason::SpansSeasons));
    assert!(!has(&m, Reason::SeasonsPastChain));
    let release = AnimeRelease {
        season: Some(season(2, 3)),
        ..release
    };
    let m = match_release(&release, &series(1, Some(12)), &c);
    assert_eq!(spans(&m).first().map(Vec::len), Some(2));
    assert!(has(&m, Reason::SpansSeasons));
    assert!(!has(&m, Reason::SeasonsPastChain));
    let release = AnimeRelease {
        season: Some(season(2, 4)),
        ..release
    };
    let m = match_release(&release, &series(1, Some(12)), &c);
    assert!(has(&m, Reason::SeasonsPastChain));
}

#[test]
fn an_extra_at_its_last_number_is_not_cut() {
    let ova = extra_entry(90, EntryKind::Ova, Some(2));
    let m = run("Example Anime OVA - 02", &ova, &Chain::unknown());
    assert_eq!(m.reasons(), &[Reason::ExtraOfEntry]);
}

#[test]
fn a_season_range_from_season_0_is_not_on_the_chain() {
    let release = AnimeRelease {
        season: Some(season(0, 2)),
        episodes: Some(parsed(n(1, 0), n(3, 0))),
        ..AnimeRelease::default()
    };
    let m = match_release(&release, &series(1, Some(24)), &two_seasons());
    assert_eq!(m.reasons(), &[Reason::SeasonNotInChain]);
}

#[test]
fn a_target_with_no_count_is_bounded_by_its_chain_season() {
    // Found by the totals property: the target gives no count, its
    // airing season on the chain plans 1.
    let c = chain(&[(1, None, false), (2, Some(1), false)]);
    let m = run("Example Anime - 01-02", &series(2, None), &c);
    // Its own reading first, cut at 1; the first season, airing too,
    // takes the absolute reading.
    assert_eq!(m.confidence(), Confidence::Ambiguous);
    assert_eq!(
        spans(&m),
        vec![
            vec![(2, Some(2), "1".to_owned())],
            vec![(1, Some(1), "1-2".to_owned())]
        ]
    );
    assert!(has(&m, Reason::ClampedToTotal));
}

mod holdings {
    use std::collections::BTreeSet;

    use domain::episode::{EpisodeNumber, EpisodeRange};
    use parser::episode_match::{EntryHoldings, Extra, Span, Status, status};

    use super::*;

    fn eps(numbers: &[&str]) -> BTreeSet<EpisodeNumber> {
        numbers
            .iter()
            .map(|n| n.parse().expect("a number"))
            .collect()
    }

    fn range(start: u32, end: u32) -> EpisodeRange {
        EpisodeRange::new(
            EpisodeNumber::whole(start).unwrap(),
            EpisodeNumber::whole(end).unwrap(),
        )
        .unwrap()
    }

    fn episodes(spans: &[(u32, u32, u32)]) -> Coverage<u32> {
        Coverage::Episodes(
            spans
                .iter()
                .map(|&(entry, start, end)| Span {
                    entry,
                    season: None,
                    episodes: range(start, end),
                })
                .collect(),
        )
    }

    fn held(owned: &[&str], watched: u32) -> EntryHoldings {
        EntryHoldings {
            owned: eps(owned),
            watched,
        }
    }

    #[test]
    fn counts_say_how_much_of_a_coverage_is_had_and_watched() {
        use parser::episode_match::{Counts, counts};
        let h = vec![(1, held(&["4", "5", "6.5"], 3))];
        let c = |cov| counts(&cov, &h);
        assert_eq!(
            c(episodes(&[(1, 1, 6)])),
            Counts {
                total: 6,
                have: 5,
                watched: 3
            }
        );
        assert_eq!(c(episodes(&[(1, 1, 6)])).status(), Status::PartlyNew);
        assert_eq!(
            c(episodes(&[(1, 5, 7), (2, 1, 2)])),
            Counts {
                total: 5,
                have: 1,
                watched: 0
            }
        );
        // Every status agrees with its counts.
        for cov in [
            episodes(&[(1, 1, 3)]),
            episodes(&[(1, 1, 5)]),
            episodes(&[(1, 7, 9)]),
        ] {
            assert_eq!(status(&cov, &h), counts(&cov, &h).status());
        }
        assert_eq!(Counts::default().status(), Status::Unknown);
        // An owned episode the progress covers counts once.
        let h = vec![(1, held(&["3"], 3))];
        assert_eq!(
            counts(&episodes(&[(1, 1, 5)]), &h),
            Counts {
                total: 5,
                have: 3,
                watched: 3
            }
        );
    }

    #[test]
    fn regular_episodes_compare_with_library_and_progress() {
        let h = vec![(1, held(&["4", "5", "6.5"], 3))];
        assert_eq!(status(&episodes(&[(1, 1, 3)]), &h), Status::Watched);
        assert_eq!(status(&episodes(&[(1, 1, 5)]), &h), Status::Owned);
        assert_eq!(status(&episodes(&[(1, 4, 5)]), &h), Status::Owned);
        assert_eq!(status(&episodes(&[(1, 5, 7)]), &h), Status::PartlyNew);
        assert_eq!(status(&episodes(&[(1, 3, 3)]), &h), Status::Watched);
        // 6.5 is an extra and does not make 6 or 7 owned.
        assert_eq!(status(&episodes(&[(1, 6, 7)]), &h), Status::New);
        assert_eq!(status(&episodes(&[(1, 7, 12)]), &h), Status::New);
        // An entry with no holdings has nothing.
        assert_eq!(status(&episodes(&[(2, 1, 1)]), &h), Status::New);
        assert_eq!(
            status(&episodes(&[(1, 1, 3), (2, 1, 1)]), &h),
            Status::PartlyNew
        );
        assert_eq!(status(&episodes(&[(1, 1, 3)]), &[]), Status::New);
    }

    #[test]
    fn a_span_over_two_entries_needs_both() {
        let h = vec![(1, held(&[], 24)), (2, held(&["1", "2"], 0))];
        assert_eq!(
            status(&episodes(&[(1, 20, 24), (2, 1, 2)]), &h),
            Status::Owned
        );
        let h = vec![(1, held(&[], 24)), (2, held(&[], 2))];
        assert_eq!(
            status(&episodes(&[(1, 20, 24), (2, 1, 2)]), &h),
            Status::Watched
        );
    }

    #[test]
    fn a_huge_range_is_counted_without_walking_it() {
        let h = vec![(1, held(&["7"], 0))];
        assert_eq!(
            status(&episodes(&[(1, 1, 4_000_000)]), &h),
            Status::PartlyNew
        );
    }

    #[test]
    fn extras_beside_regular_episodes_are_owned_or_new() {
        let h = vec![(1, held(&["12.5", "0"], 24))];
        let extra = |kind, episodes| {
            Coverage::Extra(Extra {
                entry: 1,
                kind,
                episodes,
            })
        };
        let single = |n: &str| Some(EpisodeRange::single(n.parse().unwrap()));
        assert_eq!(
            status(&extra(ExtraKind::Interstitial, single("12.5")), &h),
            Status::Owned
        );
        assert_eq!(
            status(&extra(ExtraKind::Interstitial, single("13.5")), &h),
            Status::New
        );
        assert_eq!(
            status(&extra(ExtraKind::Prologue, single("0")), &h),
            Status::Owned
        );
        assert_eq!(status(&extra(ExtraKind::Movie, None), &h), Status::Unknown);
        let ova = vec![(1, held(&["1"], 0))];
        assert_eq!(
            status(&extra(ExtraKind::Ova, Some(range(1, 2))), &ova),
            Status::PartlyNew
        );
        let ova = vec![(1, held(&["1", "2"], 0))];
        assert_eq!(
            status(&extra(ExtraKind::Ova, Some(range(1, 2))), &ova),
            Status::Owned
        );
    }

    #[test]
    fn an_extra_of_its_own_entry_counts_that_entrys_progress() {
        // The progress of an OVA, special or film entry counts its own
        // episodes, so a release matched to it is watched up to there,
        // as the same entry's unmarked releases are.
        let h = vec![(7, held(&[], 2))];
        let ova = |start, end| {
            Coverage::Extra(Extra {
                entry: 7,
                kind: ExtraKind::Ova,
                episodes: Some(range(start, end)),
            })
        };
        assert_eq!(status(&ova(2, 2), &h), Status::Watched);
        assert_eq!(status(&ova(1, 2), &h), Status::Watched);
        assert_eq!(status(&ova(2, 3), &h), Status::PartlyNew);
        assert_eq!(status(&ova(3, 3), &h), Status::New);
        let m = run(
            "Example Anime OVA - 02",
            &extra_entry(7, EntryKind::Ova, Some(3)),
            &Chain::unknown(),
        );
        let unmarked = run(
            "Example Anime - 02",
            &extra_entry(7, EntryKind::Ova, Some(3)),
            &Chain::unknown(),
        );
        assert_eq!(status(m.best().unwrap(), &h), Status::Watched);
        assert_eq!(status(unmarked.best().unwrap(), &h), Status::Watched);
        // Beside regular episodes, the progress says nothing.
        let beside = Coverage::Extra(Extra {
            entry: 7,
            kind: ExtraKind::Interstitial,
            episodes: Some(EpisodeRange::single("1.5".parse().unwrap())),
        });
        assert_eq!(status(&beside, &h), Status::New);
    }

    #[test]
    fn no_spans_have_nothing_to_compare() {
        let h = vec![(1, held(&["1"], 5))];
        assert_eq!(status(&Coverage::Episodes(Vec::new()), &h), Status::Unknown);
    }

    #[test]
    fn a_match_reading_compares_end_to_end() {
        let m = run(
            "Example Anime - 01-36 [Batch]",
            &series(1, Some(24)),
            &two_seasons(),
        );
        let h = vec![(1, held(&[], 24)), (2, held(&["1"], 0))];
        assert_eq!(status(m.best().unwrap(), &h), Status::PartlyNew);
    }
}

mod split_seasons {
    use super::*;

    /// Three finished entries of 12: a second season the tracker keeps
    /// as two cours, or three seasons.
    fn three_cours() -> Chain<u32> {
        chain(&[
            (1, Some(12), true),
            (2, Some(12), true),
            (3, Some(12), true),
        ])
    }

    #[test]
    fn a_season_number_past_its_entry_also_runs_into_the_next() {
        let m = run(
            "Example Anime S2 - 13",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::Ambiguous, "{m:?}");
        // Both fit; the season's own entry first.
        assert_eq!(
            spans(&m),
            vec![
                vec![(2, Some(2), "1".to_owned())],
                vec![(3, Some(3), "1".to_owned())],
            ]
        );
        assert!(has(&m, Reason::SeasonContinued));
    }

    #[test]
    fn only_the_next_entry_fitting_is_one_likely_reading() {
        let m = run(
            "Example Anime S01E13",
            &series(1, Some(12)),
            &chain(&[(1, Some(12), true), (2, Some(12), true)]),
        );
        assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
        assert_eq!(spans(&m), one(2, Some(2), "1"));
        assert!(has(&m, Reason::SeasonContinued));
    }

    #[test]
    fn the_reading_inside_known_totals_comes_first() {
        let m = run(
            "Example Anime S2 - 10-15",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::Ambiguous, "{m:?}");
        assert_eq!(
            spans(&m),
            vec![
                vec![
                    (2, Some(2), "10-12".to_owned()),
                    (3, Some(3), "1-3".to_owned())
                ],
                vec![(2, Some(2), "10-12".to_owned())],
            ]
        );
    }

    #[test]
    fn neither_reading_fitting_does_not_match() {
        let m = run(
            "Example Anime S2 - 40",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
    }

    #[test]
    fn part_two_is_the_next_entry_or_the_season_continued() {
        let m = run(
            "Example Anime Season 2 Part 2 - 01",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::Ambiguous, "{m:?}");
        // Both fit; for a part, the next entry first.
        assert_eq!(
            spans(&m),
            vec![
                vec![(3, Some(3), "1".to_owned())],
                vec![(2, Some(2), "1".to_owned())],
            ]
        );
        assert!(has(&m, Reason::PartMarker));
    }

    #[test]
    fn part_two_numbered_on_from_part_one() {
        // Split on the tracker: past the first cour, so the next entry.
        let m = run(
            "Example Anime Season 2 Part 2 - 13",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
        assert_eq!(spans(&m), one(3, Some(3), "1"));
        // One entry for the whole season: its own episode 13.
        let m = run(
            "Example Anime Season 2 Part 2 - 13",
            &series(2, Some(24)),
            &chain(&[(1, Some(12), true), (2, Some(24), true)]),
        );
        assert_eq!(m.confidence(), Confidence::Likely, "{m:?}");
        assert_eq!(spans(&m), one(2, Some(2), "13"));
    }

    #[test]
    fn a_season_inside_its_entry_has_one_reading() {
        let m = run(
            "Example Anime S2 - 12",
            &series(2, Some(12)),
            &three_cours(),
        );
        assert_eq!(m.confidence(), Confidence::Exact, "{m:?}");
        assert_eq!(spans(&m), one(2, Some(2), "12"));
    }
}

/// One finished season of 26, id 1: a single-season show.
fn one_season() -> Chain<u32> {
    chain(&[(1, Some(26), true)])
}

/// `name` matched as a release a feed lists, of `size` bytes.
fn listed(
    name: &str,
    target: &Target<u32>,
    chain: &Chain<u32>,
    size: Option<u64>,
) -> EpisodeMatch<u32> {
    match_listed(&anime::parse(name), target, chain, Listing { size })
}

/// Whether `m` is the whole-season pack `range` of entry `entry`.
fn is_pack(m: &EpisodeMatch<u32>, entry: u32, season: u32, range: &str) -> bool {
    m.confidence() == Confidence::Likely
        && has(m, Reason::UnnumberedPack)
        && spans(m) == one(entry, Some(season), range)
}

/// A pack of `PACK_BYTES_PER_EPISODE` per episode of 26.
const PACK_OF_26: u64 = 26 * PACK_BYTES_PER_EPISODE;

#[test]
fn an_unnumbered_listed_release_with_tags_is_a_whole_season_pack() {
    let target = series(1, Some(26));
    for name in [
        "[Example Subs] Example Show (BD 1080p)",
        "[Example Subs] Example Show [1080p]",
        "[Example Subs] Example Show [HEVC]",
        "[Example Subs] Example Show (DVD)",
        "[Example Subs] Example Show [WEB-DL]",
    ] {
        let m = listed(name, &target, &one_season(), None);
        assert!(is_pack(&m, 1, 1, "1-26"), "{name}: {m:?}");
        assert!(m.confidence() < Confidence::Exact);
    }
    // The same name as a file inside a release is never a pack.
    let m = run(
        "[Example Subs] Example Show (BD 1080p)",
        &target,
        &one_season(),
    );
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::NoNumber));
}

#[test]
fn an_untagged_unnumbered_release_is_a_pack_only_by_its_size() {
    let target = series(1, Some(26));
    let name = "[Example Subs] Example Show";
    let m = listed(name, &target, &one_season(), Some(PACK_OF_26));
    assert!(is_pack(&m, 1, 1, "1-26"), "{m:?}");
    for size in [None, Some(PACK_OF_26 - 1), Some(1_200_000_000)] {
        let m = listed(name, &target, &one_season(), size);
        assert_eq!(m.confidence(), Confidence::NoMatch, "{size:?}");
        assert!(has(&m, Reason::NoNumber), "{size:?}");
    }
}

#[test]
fn kind_words_keep_an_unnumbered_release_out_of_the_season() {
    let target = series(1, Some(26));
    for name in [
        "[Example Subs] Example Show Movie (BD 1080p)",
        "[Example Subs] Example Show The Movie (BD 1080p)",
        "[Example Subs] Example Show OVA (BD 1080p)",
        "[Example Subs] Example Show Special (BD 1080p)",
        "[Example Subs] Example Show SP (BD 1080p)",
        "[Example Subs] Example Show Recap (BD 1080p)",
        "[Example Subs] Example Show NCOP (BD 1080p)",
        "[Example Subs] Example Show NCED (BD 1080p)",
        "[Example Subs] Example Show PV (BD 1080p)",
        "[Example Subs] Example Show Trailer (BD 1080p)",
    ] {
        let m = listed(name, &target, &one_season(), Some(PACK_OF_26));
        assert_eq!(m.confidence(), Confidence::NoMatch, "{name}: {m:?}");
        assert!(!has(&m, Reason::UnnumberedPack), "{name}");
    }
}

#[test]
fn an_unnumbered_film_on_a_film_entry_is_unchanged() {
    let film = extra_entry(5, EntryKind::Movie, Some(1));
    let name = "[Example Subs] Example Feature (BD 1080p)";
    let m = listed(name, &film, &Chain::unknown(), Some(PACK_OF_26));
    assert_eq!(m, run(name, &film, &Chain::unknown()));
    assert!(has(&m, Reason::NoNumber));
}

#[test]
fn an_unnumbered_pack_needs_a_series_of_several_known_episodes() {
    let name = "[Example Subs] Example Show (BD 1080p)";
    // One episode.
    let m = listed(
        name,
        &series(1, Some(1)),
        &chain(&[(1, Some(1), true)]),
        None,
    );
    assert!(has(&m, Reason::NoNumber), "{m:?}");
    // An unknown count.
    let m = listed(name, &series(1, None), &chain(&[(1, None, false)]), None);
    assert_eq!(m.confidence(), Confidence::NoMatch);
    assert!(has(&m, Reason::NoNumber), "{m:?}");
    // No usable chain: the season cannot be told.
    let m = listed(name, &series(1, Some(26)), &Chain::unknown(), None);
    assert!(has(&m, Reason::NoNumber), "{m:?}");
    // A part above 1 is not the whole entry.
    let m = listed(
        "[Example Subs] Example Show Part 2 (BD 1080p)",
        &series(1, Some(26)),
        &one_season(),
        None,
    );
    assert!(!has(&m, Reason::UnnumberedPack), "{m:?}");
}

#[test]
fn an_unnumbered_pack_on_a_longer_chain_needs_a_season_word() {
    let name = "[Example Subs] Example Show (BD 1080p)";
    for target in [series(1, Some(24)), series(2, Some(12))] {
        let m = listed(name, &target, &two_seasons(), None);
        assert_eq!(m.confidence(), Confidence::NoMatch, "{m:?}");
        assert!(has(&m, Reason::NoNumber));
    }
    let m = listed(
        "[Example Subs] Example Show S2 (BD 1080p)",
        &series(2, Some(12)),
        &two_seasons(),
        None,
    );
    assert!(is_pack(&m, 2, 2, "1-12"), "{m:?}");
    let m = listed(
        "[Example Subs] Example Show Season 1 [1080p]",
        &series(1, Some(24)),
        &two_seasons(),
        None,
    );
    assert!(is_pack(&m, 1, 1, "1-24"), "{m:?}");
    // A season off the chain.
    let m = listed(
        "[Example Subs] Example Show S3 (BD 1080p)",
        &series(1, Some(24)),
        &two_seasons(),
        None,
    );
    assert_eq!(m.confidence(), Confidence::NoMatch);
}

#[test]
fn disc_volumes_match_nothing() {
    let target = series(1, Some(26));
    for name in [
        "[Example Subs] Example Show - Volume 1-3 (BD 720p)",
        "[Example Subs] Example Show Vol.2 [BD 1080p] [Batch]",
    ] {
        for m in [
            run(name, &target, &one_season()),
            listed(name, &target, &one_season(), Some(PACK_OF_26)),
        ] {
            assert_eq!(m.confidence(), Confidence::NoMatch, "{name}: {m:?}");
            assert_eq!(m.reasons(), [Reason::Volumes], "{name}");
        }
    }
}
