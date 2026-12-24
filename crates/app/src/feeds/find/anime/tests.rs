// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use domain::episode::EpisodeNumber;
use parser::{
    episode_match::{EntryHoldings, Span},
    languages::Variant,
};
use proptest::prelude::*;
use sources::fake::release;
use tracker::MediaFormat;

use super::*;
use crate::{
    feeds::find::tests::{Feeds, PLAIN, titles},
    services::anime::tests::fake_chain,
};

const SEASON_1: RemoteId = RemoteId(1);
const SEASON_2: RemoteId = RemoteId(2);

/// Season 1 (12 episodes, finished), then season 2 (12 planned, airing).
fn on(target: RemoteId) -> Episodes {
    let chain = fake_chain(&[(1, Some(12), true), (2, Some(12), false)]);
    Episodes::new(target, Some(MediaFormat::Tv), None, Some(&chain))
}

fn work(target: RemoteId) -> AnimeWork {
    let mut t = titles("Example Anime");
    if target == SEASON_2 {
        t.english = Some("Example Anime 2nd Season".into());
    }
    AnimeWork::new(&t, on(target))
}

fn found(title: &str, target: RemoteId) -> AnimeFound {
    score(
        &FeedId::parse("feed").unwrap(),
        release("x", title, 1),
        &work(target),
    )
}

fn ep(n: u32) -> EpisodeNumber {
    EpisodeNumber::whole(n).unwrap()
}

fn span(entry: RemoteId, season: u32, lo: u32, hi: u32) -> Span<RemoteId> {
    Span {
        entry,
        season: Some(Season::new(season)),
        episodes: EpisodeRange::new(ep(lo), ep(hi)).unwrap(),
    }
}

fn placed(spans: Vec<Span<RemoteId>>) -> Covers {
    Covers::Placed(Coverage::Episodes(spans))
}

fn search(feeds: &Feeds, target: RemoteId) -> AnimeResults {
    let mut results = AnimeResults::default();
    run(
        &feeds.service,
        "Example Anime",
        &work(target),
        &Cancel::default(),
        |u| results.apply(u),
    );
    results
}

#[test]
fn only_feeds_marked_anime_are_searched() {
    let feeds = Feeds::new();
    let (_, manga) = feeds.add("Manga Feed", PLAIN);
    let (_, anime) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    let (_, both) = feeds.add_for("Both", PLAIN, &[FeedMedia::Manga, FeedMedia::Anime]);
    anime.put([release("x", "Example Anime - 03", 1)]);
    both.put([release("x", "Example Anime - 04", 2)]);
    let results = search(&feeds, SEASON_1);
    assert_eq!(manga.queries().len(), 0);
    assert_eq!(results.total, 2);
    let names: Vec<_> = results.feeds.unwrap().into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["Anime Feed", "Both"]);
    assert_eq!(results.found.len(), 2);
}

#[test]
fn no_anime_feed_is_the_empty_state() {
    let feeds = Feeds::new();
    let (_, manga) = feeds.add("Manga Feed", PLAIN);
    let results = search(&feeds, SEASON_1);
    assert_eq!(results.total, 0);
    assert_eq!(results.feeds, Some(Vec::new()));
    assert!(!results.running());
    assert_eq!(manga.queries().len(), 0);
}

#[test]
fn releases_are_grouped_by_the_episodes_they_cover() {
    let feeds = Feeds::new();
    let (id, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    a.put([
        release(
            "x",
            "[Example Subs] Example Anime - 03 [1080p][Sub ES Castellano]",
            10,
        ),
        release(
            "x",
            "[Other Subs] Example Anime - 03 (720p) [Dual Audio Latino]",
            30,
        ),
        release(
            "x",
            "[Example Subs] Example Anime (01-12) [BD 1080p] [Batch]",
            20,
        ),
        release("x", "[Example Subs] Example Anime - 05 [1080p]", 3),
        release("x", "[Example Subs] Example Anime - 15 [1080p]", 4),
        release("x", "[Example Subs] Example Anime S2 - 03 [1080p]", 5),
    ]);
    let results = search(&feeds, SEASON_1);
    assert_eq!(results.found.len(), 6);
    assert_eq!((results.strong(), results.weak()), (4, 2));
    let mut have = AnimeHoldings::default();
    have.entries.push((
        SEASON_1,
        EntryHoldings {
            owned: [ep(3), ep(4)].into(),
            watched: 2,
        },
    ));
    let position = PlaybackPosition::from_millis(760_000, 1_440_000).unwrap();
    have.positions.insert((SEASON_1, ep(5)), position);
    let on = on(SEASON_1);
    let groups = results.groups(false, &have, &on);
    let covers: Vec<&Covers> = groups.iter().map(|g| &g.covers).collect();
    assert_eq!(
        covers,
        [
            &placed(vec![span(SEASON_1, 1, 1, 12)]),
            &placed(vec![span(SEASON_1, 1, 3, 3)]),
            &placed(vec![span(SEASON_1, 1, 5, 5)]),
        ]
    );
    assert!(groups[0].batch && !groups[1].batch);
    assert_eq!(groups[0].tag, CoverageTag::OnDiskOf { have: 4, total: 12 });
    assert_eq!(groups[1].tag, CoverageTag::OnDisk);
    assert_eq!(groups[2].tag, CoverageTag::Watching(position));
    // Two releases of episode 3, more seeders first on equal scores.
    assert_eq!(groups[1].items.len(), 2);
    let best = &results.found[groups[1].best()];
    assert_eq!(best.release.item.seeders, Some(30));
    assert_eq!(best.picked().feed, id);
    // The sequel's episodes, by absolute number or season, are weak on
    // the first season's page, and come after the strong ones.
    let all = results.groups(true, &have, &on);
    assert_eq!(all.len(), 4, "both sequel releases cover S2 episode 3");
    assert_eq!(all[3].covers, placed(vec![span(SEASON_2, 2, 3, 3)]));
    assert_eq!(all[3].items.len(), 2);
    assert_eq!(all[3].tag, CoverageTag::New);
}

#[test]
fn the_sequel_is_strong_on_its_own_page() {
    let f = found("[Example Subs] Example Anime S2 - 03 [1080p]", SEASON_2);
    assert_eq!(f.strength, Strength::Strong);
    let f = found("[Example Subs] Example Anime S2 - 03 [1080p]", SEASON_1);
    assert_eq!(f.strength, Strength::Weak);
}

#[test]
fn a_season_in_the_title_words_places_the_release() {
    // `II` ends the title, which the parser keeps: the hint places it.
    let f = found("[Example Subs] Example Anime II - 04 [1080p]", SEASON_1);
    assert_eq!(f.name.season, None);
    assert_eq!(f.strength, Strength::Weak, "a sequel on the first page");
    assert_eq!(
        f.episodes.best(),
        Some(&Coverage::Episodes(vec![span(SEASON_2, 2, 4, 4)]))
    );
    let f = found("[Example Subs] Example Anime II - 04 [1080p]", SEASON_2);
    assert_eq!(f.strength, Strength::Strong);
    assert!(f.episodes.confidence() >= Confidence::Likely);
    // The work's own title says the season: the page's entry.
    let f = found(
        "[Example Subs] Example Anime 2nd Season - 04 [1080p]",
        SEASON_2,
    );
    assert_eq!(f.strength, Strength::Strong);
    assert_eq!(
        f.episodes.best(),
        Some(&Coverage::Episodes(vec![span(SEASON_2, 2, 4, 4)]))
    );
}

#[test]
fn what_cannot_be_placed_is_weak_with_its_raw_numbers() {
    // Past season 1's final count with no later season: nothing maps.
    let chain = fake_chain(&[(1, Some(12), true)]);
    let one = Episodes::new(SEASON_1, None, None, Some(&chain));
    let w = AnimeWork::new(&titles("Example Anime"), one.clone());
    let f = score(
        &FeedId::parse("feed").unwrap(),
        release("x", "Example Anime - 30", 1),
        &w,
    );
    assert_eq!(f.episodes.confidence(), Confidence::NoMatch);
    assert_eq!(f.strength, Strength::Weak);
    let mut results = AnimeResults::default();
    results.found.push(f);
    results.chosen.push(0);
    assert_eq!(results.groups(false, &AnimeHoldings::default(), &one), []);
    let groups = results.groups(true, &AnimeHoldings::default(), &one);
    assert_eq!(
        groups[0].covers,
        Covers::Raw {
            season: None,
            episodes: EpisodeRange::new(ep(30), ep(30)),
        }
    );
    assert_eq!(groups[0].tag, CoverageTag::Unknown);
    // A dropped title never shows.
    let f = score(
        &FeedId::parse("feed").unwrap(),
        release("x", "Unrelated Story - 03", 1),
        &w,
    );
    assert_eq!(f.strength, Strength::Dropped);
}

#[test]
fn an_ambiguous_release_follows_the_chosen_reading() {
    // `- 03` on the second season's page: its own episode 3, or absolute
    // episode 3 (season 1's).
    let feeds = Feeds::new();
    let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    a.put([release("x", "[Example Subs] Example Anime - 03 [1080p]", 1)]);
    let mut results = search(&feeds, SEASON_2);
    let f = &results.found[0];
    assert_eq!(f.episodes.confidence(), Confidence::Ambiguous);
    assert_eq!(f.strength, Strength::Strong);
    let on = on(SEASON_2);
    let have = AnimeHoldings::default();
    assert_eq!(results.reading(0), 0);
    assert_eq!(
        results.groups(false, &have, &on)[0].covers,
        placed(vec![span(SEASON_2, 2, 3, 3)])
    );
    assert!(results.choose(0, 1));
    assert!(!results.choose(0, 1), "already chosen");
    assert!(!results.choose(0, 2), "no such reading");
    assert!(!results.choose(5, 0), "no such release");
    assert_eq!(
        results.groups(false, &have, &on)[0].covers,
        placed(vec![span(SEASON_1, 1, 3, 3)])
    );
}

#[test]
fn tags_keep_audio_and_subtitles_apart() {
    let f = found(
        "[Example Subs] Example Anime - 03 [BD 1080p HEVC 10bit][Dual Audio Latino][Sub ES Castellano]",
        SEASON_1,
    );
    let latino = Lang {
        language: Language::Spanish,
        variant: Some(Variant::Latino),
    };
    let castellano = Lang {
        language: Language::Spanish,
        variant: Some(Variant::Castellano),
    };
    assert_eq!(
        f.tags,
        [
            Tag::Resolution(Resolution::P1080),
            Tag::Codec(VideoCodec::H265),
            Tag::BitDepth(BitDepth::Ten),
            Tag::Source(Source::Bd),
            Tag::DualAudio,
            Tag::Audio(latino),
            Tag::Subtitles(castellano),
        ]
    );
    assert!(f.tags[5].is_dub());
    let f = found(
        "[Example Subs] Example Anime - 03 [Audio JP][Multi-Subs][ES]",
        SEASON_1,
    );
    let jp = Lang::plain(Language::Japanese);
    assert_eq!(
        f.tags,
        [
            Tag::Audio(jp),
            Tag::MultiSubs,
            Tag::Language(Lang::plain(Language::Spanish))
        ]
    );
    assert!(!f.tags[0].is_dub());
    let f = found("[Example Subs] Example Anime - 03 [RAW]", SEASON_1);
    assert_eq!(f.tags, [Tag::Raw]);
}

#[test]
fn coverage_tags_say_what_the_user_has() {
    let mut have = AnimeHoldings::default();
    have.entries.push((
        SEASON_1,
        EntryHoldings {
            owned: [ep(4)].into(),
            watched: 3,
        },
    ));
    let tag = |have: &AnimeHoldings, lo, hi| {
        CoverageTag::of(&placed(vec![span(SEASON_1, 1, lo, hi)]), have)
    };
    assert_eq!(tag(&have, 1, 3), CoverageTag::Watched);
    assert_eq!(tag(&have, 1, 4), CoverageTag::OnDisk);
    assert_eq!(
        tag(&have, 4, 6),
        CoverageTag::OnDiskOf { have: 1, total: 3 }
    );
    assert_eq!(tag(&have, 7, 7), CoverageTag::New);
    // A watched episode with a stale position is watched.
    let p = PlaybackPosition::from_millis(1_000, 2_000).unwrap();
    have.positions.insert((SEASON_1, ep(2)), p);
    have.positions.insert((SEASON_1, ep(4)), p);
    assert_eq!(tag(&have, 2, 2), CoverageTag::Watched);
    assert_eq!(tag(&have, 4, 4), CoverageTag::Watching(p));
    assert_eq!(
        tag(&have, 4, 5),
        CoverageTag::OnDiskOf { have: 1, total: 2 }
    );
    assert_eq!(
        CoverageTag::of(
            &Covers::Raw {
                season: None,
                episodes: None
            },
            &have
        ),
        CoverageTag::Unknown
    );
}

#[test]
fn a_cancelled_search_sends_nothing() {
    let feeds = Feeds::new();
    let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    a.put([release("x", "Example Anime - 03", 1)]);
    let cancel = Cancel::default();
    cancel.cancel();
    let mut sent = 0;
    run(
        &feeds.service,
        "Example Anime",
        &work(SEASON_1),
        &cancel,
        |_| {
            sent += 1;
        },
    );
    assert_eq!(sent, 0);
    assert_eq!(a.queries().len(), 0);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Every release shown is in exactly one group, and groups never
    /// repeat a coverage, whatever the names and chosen readings.
    #[test]
    fn groups_partition_the_shown_releases(
        names in proptest::collection::vec(
            (0u32..30, proptest::option::of(1u32..4), proptest::bool::ANY, 0usize..3),
            0..24,
        ),
        with_weak in proptest::bool::ANY,
    ) {
        let w = work(SEASON_2);
        let mut results = AnimeResults::default();
        for (n, season, range, _) in &names {
            let s = season.map_or_default(|s| format!("S{s} "));
            let e = if *range { format!("{n:02}-{:02}", n + 3) } else { format!("{n:02}") };
            let title = format!("[Example Subs] Example Anime {s}- {e} [1080p]");
            results.found.push(score(&FeedId::parse("feed").unwrap(), release("x", &title, 1), &w));
            results.chosen.push(0);
        }
        for (i, (_, _, _, pick)) in names.iter().enumerate() {
            results.choose(i, *pick);
        }
        let groups = results.groups(with_weak, &AnimeHoldings::default(), &on(SEASON_2));
        let mut seen = vec![0u8; results.found.len()];
        for g in &groups {
            prop_assert!(!g.items.is_empty());
            for &i in &g.items {
                seen[i] += 1;
                let covers = results.covers(i);
                prop_assert_eq!(covers.as_ref(), Some(&g.covers));
            }
        }
        for (i, f) in results.found.iter().enumerate() {
            let shown = f.strength == Strength::Strong || (with_weak && f.strength == Strength::Weak);
            prop_assert_eq!(seen[i], u8::from(shown));
        }
        for (i, a) in groups.iter().enumerate() {
            prop_assert!(groups[i + 1..].iter().all(|b| b.covers != a.covers));
        }
    }
}

#[test]
fn two_languages_said_replace_the_dual_and_multi_chips() {
    let f = found(
        "[Example Subs] Example Anime - 03 [Dual Audio JP EN][Multi-Subs EN ES]",
        SEASON_1,
    );
    let (jp, en, es) = (
        Lang::plain(Language::Japanese),
        Lang::plain(Language::English),
        Lang::plain(Language::Spanish),
    );
    assert_eq!(
        f.tags,
        [
            Tag::Audio(jp),
            Tag::Audio(en),
            Tag::Subtitles(en),
            Tag::Subtitles(es)
        ]
    );
}

/// The results of `items` as found on `target`'s page, every reading the
/// first.
fn found_all(target: RemoteId, items: &[&str]) -> AnimeResults {
    let mut r = AnimeResults::default();
    for title in items {
        r.found.push(found(title, target));
        r.chosen.push(0);
    }
    r
}

#[test]
fn a_group_is_a_batch_by_its_markers_or_its_episodes() {
    assert!(!found("Example Anime - 03", SEASON_1).batch());
    assert!(found("Example Anime - 03 [Batch]", SEASON_1).batch());
    assert!(found("Example Anime - 03 Complete", SEASON_1).batch());
    assert!(
        !found("Example Anime (01-12)", SEASON_1).batch(),
        "no marker"
    );
    let on = on(SEASON_1);
    let have = AnimeHoldings::default();
    let batch = |items: &[&str]| -> Vec<bool> {
        found_all(SEASON_1, items)
            .groups(true, &have, &on)
            .iter()
            .map(|g| g.batch)
            .collect()
    };
    // A range, or a span over two seasons of one episode each.
    assert_eq!(batch(&["Example Anime (01-12)"]), [true]);
    assert_eq!(batch(&["Example Anime (12-13)"]), [true]);
    assert_eq!(batch(&["Example Anime - 03"]), [false]);
    // A marker on any release of the group makes it one.
    assert_eq!(
        batch(&["Example Anime - 03", "Example Anime - 03 [Batch]"]),
        [true]
    );
    // Raw numbers: a range is a batch.
    let chain = fake_chain(&[(1, Some(12), true)]);
    let one = Episodes::new(SEASON_1, None, None, Some(&chain));
    let w = AnimeWork::new(&titles("Example Anime"), one.clone());
    let mut r = AnimeResults::default();
    for t in ["Example Anime - 30-31", "Example Anime - 40"] {
        r.found.push(score(
            &FeedId::parse("feed").unwrap(),
            release("x", t, 1),
            &w,
        ));
        r.chosen.push(0);
    }
    let raw: Vec<bool> = r
        .groups(true, &have, &one)
        .iter()
        .map(|g| g.batch)
        .collect();
    assert_eq!(raw, [true, false]);
}

#[test]
fn groups_follow_the_chain_and_name_their_best() {
    let mut r = found_all(
        SEASON_2,
        &[
            "[A] Example Anime S2 - 01 [1080p]",
            "[B] Example Anime - 03 [1080p]",
        ],
    );
    // The second is ambiguous; read as the first season's episode 3, it
    // sorts before the second season's episode 1.
    assert!(r.choose(1, 1));
    let on = on(SEASON_2);
    let groups = r.groups(false, &AnimeHoldings::default(), &on);
    assert_eq!(groups[0].covers, placed(vec![span(SEASON_1, 1, 3, 3)]));
    assert_eq!(groups[0].best(), 1);
    assert_eq!(groups[1].best(), 0);
}

#[test]
fn a_title_naming_another_season_than_the_works_is_placed_there() {
    // The work has only a season title; the release names season 3,
    // which the chain does not have.
    let mut t = titles("Example Anime 2nd Season");
    t.synonyms.clear();
    let w = AnimeWork::new(&t, on(SEASON_2));
    let f = score(
        &FeedId::parse("feed").unwrap(),
        release("x", "Example Anime III - 04", 1),
        &w,
    );
    assert_eq!(f.episodes.best(), None);
    // The same season as the work's title: the page's entry.
    let f = score(
        &FeedId::parse("feed").unwrap(),
        release("x", "Example Anime II - 04", 1),
        &w,
    );
    assert_eq!(
        f.episodes.best(),
        Some(&Coverage::Episodes(vec![span(SEASON_2, 2, 4, 4)]))
    );
}

#[test]
fn a_search_runs_until_every_feed_answered() {
    let mut r = AnimeResults::default();
    assert!(r.running(), "the feeds are not listed yet");
    r.apply(Update::Feeds {
        rows: vec![FeedRow {
            id: FeedId::parse("feed").unwrap(),
            name: "Anime Feed".into(),
            state: FeedState::Searching,
            left_out: crate::feeds::find::LeftOut::default(),
        }],
        total: 1,
    });
    assert!(r.running());
    r.apply(Update::Answer {
        index: 0,
        result: Ok(vec![found("Example Anime - 03", SEASON_1)]),
        left_out: crate::feeds::find::LeftOut::default(),
    });
    assert!(!r.running());
    assert_eq!(r.found.len(), 1);
    assert_eq!(r.reading(0), 0);
    // An answer for no row is ignored.
    r.apply(Update::Answer {
        index: 4,
        result: Ok(vec![found("Example Anime - 04", SEASON_1)]),
        left_out: crate::feeds::find::LeftOut::default(),
    });
    assert_eq!(r.found.len(), 1);
}

#[test]
fn a_split_cour_match_preselects_the_next_season() {
    // A second season the tracker keeps as two cours: `S2 - 13` is
    // absolute episode 13 inside season 2's entry, or the season run on
    // into the next entry from its episode 1. The design preselects the
    // next season; the user can still pick the other.
    let chain = fake_chain(&[
        (1, Some(12), true),
        (2, Some(12), true),
        (3, Some(12), true),
    ]);
    let on = Episodes::new(SEASON_2, Some(MediaFormat::Tv), None, Some(&chain));
    let w = AnimeWork::new(&titles("Example Anime"), on.clone());
    let feeds = Feeds::new();
    let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    a.put([
        release("x", "[Example Subs] Example Anime S2 - 13 [1080p]", 1),
        release(
            "y",
            "[Example Subs] Example Anime Season 2 Part 2 - 01 [1080p]",
            2,
        ),
    ]);
    let mut results = AnimeResults::default();
    run(
        &feeds.service,
        "Example Anime",
        &w,
        &Cancel::default(),
        |u| {
            results.apply(u);
        },
    );
    let next = placed(vec![span(RemoteId(3), 3, 1, 1)]);
    for ix in 0..2 {
        let f = &results.found[ix];
        assert_eq!(f.episodes.confidence(), Confidence::Ambiguous, "{f:?}");
        assert_eq!(results.covers(ix), Some(next.clone()), "{ix}");
        assert_eq!(f.preselected, results.reading(ix));
    }
    // `S2 - 13` reads season 2's own entry first: the second reading.
    assert_eq!(results.reading(0), 1);
    // A part reads the next entry first already.
    assert_eq!(results.reading(1), 0);
    // Another pick still wins.
    let other = 1 - results.reading(0);
    assert!(results.choose(0, other));
    assert_eq!(
        results.covers(0),
        Some(placed(vec![span(SEASON_2, 2, 1, 1)]))
    );
}

#[test]
fn an_absolute_or_relative_match_keeps_the_pages_own_reading() {
    let f = found("[Example Subs] Example Anime - 03 [1080p]", SEASON_2);
    assert_eq!(f.episodes.confidence(), Confidence::Ambiguous);
    assert_eq!(f.preselected, 0);
}

#[test]
fn the_episode_field_keeps_the_groups_holding_it() {
    let feeds = Feeds::new();
    let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    a.put([
        release("x", "[Example Subs] Example Anime - 03 [1080p]", 1),
        release("x", "[Example Subs] Example Anime - 05 [1080p]", 2),
        release("x", "[Example Subs] Example Anime (01-12) [Batch]", 3),
        release("x", "[Example Subs] Example Anime S2 - 05 [1080p]", 4),
        release("x", "[Example Subs] Example Anime - OVA 05 [1080p]", 5),
    ]);
    let results = search(&feeds, SEASON_1);
    let on = on(SEASON_1);
    let have = AnimeHoldings::default();
    let all = results.groups_for(true, &have, &on, None);
    assert_eq!(all, results.groups(true, &have, &on));
    let five = results.groups_for(false, &have, &on, Some(ep(5)));
    let covers: Vec<_> = five.iter().map(|g| g.covers.clone()).collect();
    assert_eq!(
        covers,
        [
            placed(vec![span(SEASON_1, 1, 1, 12)]),
            placed(vec![span(SEASON_1, 1, 5, 5)]),
        ],
        "the sequel's episode 5 is another entry's"
    );
    assert_eq!(
        results.groups_for(true, &have, &on, Some(ep(13))),
        Vec::new()
    );
    // The weak count follows the episode.
    assert_eq!(results.weak_for(&on, None), results.weak());
    let weak5 = results.weak_for(&on, Some(ep(5)));
    let weak3 = results.weak_for(&on, Some(ep(3)));
    assert_eq!(
        (results.weak(), weak3, weak5),
        (2, 0, 1),
        "of the two weak, one holds episode 5"
    );
}

#[test]
fn a_group_holds_an_episode_of_its_entry_only() {
    let e = |n| ep(n);
    let range = |a, b| EpisodeRange::new(e(a), e(b)).unwrap();
    let episodes = placed(vec![span(SEASON_1, 1, 1, 12), span(SEASON_2, 2, 1, 3)]);
    assert!(episodes.holds(SEASON_1, e(12)));
    assert!(episodes.holds(SEASON_2, e(3)));
    assert!(!episodes.holds(SEASON_2, e(4)));
    assert!(!episodes.holds(RemoteId(3), e(1)));
    let extra = |entry, episodes| {
        Covers::Placed(Coverage::Extra(parser::episode_match::Extra {
            entry,
            kind: parser::episode_match::ExtraKind::Ova,
            episodes,
        }))
    };
    assert!(extra(SEASON_1, Some(range(1, 2))).holds(SEASON_1, e(2)));
    assert!(!extra(SEASON_1, Some(range(1, 2))).holds(SEASON_1, e(3)));
    assert!(!extra(SEASON_2, Some(range(1, 2))).holds(SEASON_1, e(1)));
    assert!(
        !extra(SEASON_1, None).holds(SEASON_1, e(1)),
        "an unnumbered film"
    );
    let raw = |episodes| Covers::Raw {
        season: Some(Season::new(4)),
        episodes,
    };
    assert!(raw(Some(range(26, 28))).holds(SEASON_1, e(27)));
    assert!(
        raw(Some(range(26, 28))).holds(SEASON_2, e(26)),
        "raw numbers hold for any entry"
    );
    assert!(!raw(Some(range(26, 28))).holds(SEASON_1, e(29)));
    assert!(
        raw(None).holds(SEASON_1, e(1)),
        "no numbers may hold any episode"
    );
}

/// A single-season show of 26 episodes, finished, entry 1.
fn single_season() -> Episodes {
    let chain = fake_chain(&[(1, Some(26), true)]);
    Episodes::new(SEASON_1, Some(MediaFormat::Tv), Some(26), Some(&chain))
}

/// `items` (title, seeders, size in bytes) as a search finds them for
/// "Example Show" on [`single_season`].
fn single_season_results(items: &[(&str, u32, Option<u64>)]) -> AnimeResults {
    let work = AnimeWork::new(&titles("Example Show"), single_season());
    let feed = FeedId::parse("feed").unwrap();
    let mut results = AnimeResults::default();
    for (title, seeders, size) in items {
        let mut r = release("x", title, 1);
        r.item.seeders = Some(*seeders);
        r.item.size = *size;
        let found = score(&feed, r, &work);
        results.chosen.push(found.preselected);
        results.found.push(found);
    }
    results
}

#[test]
fn an_unnumbered_season_pack_is_a_strong_batch_of_the_season() {
    let results = single_season_results(&[
        ("[Example Subs] Example Show (BD 1080p)", 41, None),
        ("[Other Subs] Example Show (01-26) [BD 1080p]", 3, None),
        ("[Third Subs] Example Show [Batch] [720p]", 2, None),
        ("[Example Subs] Example Show - 04 [1080p]", 9, None),
    ]);
    let pack = &results.found[0];
    assert_eq!(pack.strength, Strength::Strong, "{:?}", pack.episodes);
    assert_eq!(pack.episodes.confidence(), Confidence::Likely);
    assert!(pack.inferred() && !pack.batch());
    assert_eq!((results.strong(), results.weak()), (4, 0));
    let on = single_season();
    let groups = results.groups(false, &AnimeHoldings::default(), &on);
    assert_eq!(groups.len(), 2);
    let season = &groups[0];
    assert_eq!(season.covers, placed(vec![span(SEASON_1, 1, 1, 26)]));
    assert!(season.batch, "shown as a batch");
    // The range pack (exact), then the explicit batch, then the inferred
    // pack, though it has the most seeders.
    assert_eq!(season.items, [1, 2, 0]);
    // It holds any episode of the season, so a narrowed list keeps it.
    let four = results.groups_for(false, &AnimeHoldings::default(), &on, Some(ep(4)));
    assert_eq!(four.len(), 2);
    assert!(four[0].items.contains(&0));
}

#[test]
fn an_untagged_unnumbered_release_is_a_pack_by_its_size() {
    let name = "[Example Subs] Example Show";
    let results = single_season_results(&[
        (
            name,
            41,
            Some(26 * parser::episode_match::PACK_BYTES_PER_EPISODE),
        ),
        (name, 41, Some(300 * 1024 * 1024)),
    ]);
    assert_eq!(results.found[0].strength, Strength::Strong);
    assert_eq!(results.found[1].strength, Strength::Weak);
}

#[test]
fn disc_volumes_are_a_weak_batch_with_no_numbers() {
    let results = single_season_results(&[(
        "[Example Subs] Example Show - Volume 1-3 (BD 720p)",
        5,
        None,
    )]);
    let found = &results.found[0];
    assert_eq!(
        found.title.strength,
        Strength::Strong,
        "the title ends before it"
    );
    assert_eq!(found.strength, Strength::Weak);
    assert!(found.batch());
    let groups = results.groups(true, &AnimeHoldings::default(), &single_season());
    assert_eq!(
        groups[0].covers,
        Covers::Raw {
            season: None,
            episodes: None
        }
    );
    assert!(groups[0].batch);
}

#[test]
fn a_narrowed_list_keeps_weak_releases_with_no_numbers() {
    let results = single_season_results(&[
        (
            "[Example Subs] Example Show - Volume 4-6 (BD 720p)",
            5,
            None,
        ),
        ("[Example Subs] Example Show [Sub EN]", 5, None),
        ("[Example Subs] Example Show S2 - 07 [1080p]", 5, None),
        ("[Example Subs] Example Show - 03 [1080p]", 5, None),
    ]);
    let on = single_season();
    assert_eq!(results.weak(), 3);
    // Episode 3: the two with no numbers may hold it; season 2's
    // episode 7 cannot.
    assert_eq!(results.weak_for(&on, Some(ep(3))), 2);
    let have = AnimeHoldings::default();
    let groups = results.groups_for(true, &have, &on, Some(ep(3)));
    let mut items: Vec<usize> = groups.iter().flat_map(|g| g.items.clone()).collect();
    items.sort_unstable();
    assert_eq!(items, [0, 1, 3]);
}
