// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scoring anime release titles against a work. Every title here is made
//! up (ADR 0004).

use std::time::{Duration, Instant};

use domain::library::MediaKind;
use parser::anime::{AnimeRelease, parse};
use parser::matching::{
    AnimeMatch, HintSource, Marker, STRONG, SeasonHint, Strength, TitleHints, TitleMatchKind,
    TitleSource, Titles, Work, romanise, title_hints,
};

fn work(romaji: Option<&str>, english: Option<&str>, synonyms: &[&str]) -> Work {
    let synonyms: Vec<String> = synonyms.iter().map(|s| (*s).to_owned()).collect();
    Work::new(
        MediaKind::Anime,
        Titles {
            romaji,
            english,
            native: None,
            synonyms: &synonyms,
        },
    )
}

/// The first season.
fn first() -> Work {
    let synonyms = ["Example Anime (TV)".to_owned()];
    Work::new(
        MediaKind::Anime,
        Titles {
            romaji: Some("Shinsekai Kouro"),
            english: Some("Example Anime"),
            native: Some("サンプルアニメ"),
            synonyms: &synonyms,
        },
    )
}

/// The second season.
fn second() -> Work {
    work(
        Some("Shinsekai Kouro 2nd Season"),
        Some("Example Anime Season 2"),
        &["Example Anime II"],
    )
}

/// A film.
fn film() -> Work {
    work(
        Some("Gekijouban Shinsekai Kouro"),
        Some("Example Anime the Movie"),
        &[],
    )
}

/// A second season known by its subtitle.
fn arc() -> Work {
    work(None, Some("Example Anime 2nd Season: The Second Arc"), &[])
}

fn titled(title: &str) -> AnimeRelease {
    AnimeRelease {
        title: Some(title.to_owned()),
        ..AnimeRelease::default()
    }
}

struct Case {
    name: &'static str,
    work: fn() -> Work,
    kind: TitleMatchKind,
    source: Option<TitleSource>,
    strength: Strength,
}

const fn case(
    name: &'static str,
    work: fn() -> Work,
    kind: TitleMatchKind,
    source: Option<TitleSource>,
    strength: Strength,
) -> Case {
    Case {
        name,
        work,
        kind,
        source,
        strength,
    }
}

fn check(c: &Case) -> AnimeMatch {
    let m = (c.work)().score_anime(&parse(c.name));
    assert_eq!(m.title.kind, c.kind, "{}: {m:?}", c.name);
    assert_eq!(m.title.source, c.source, "{}: {m:?}", c.name);
    assert_eq!(m.strength, c.strength, "{}: {m:?}", c.name);
    assert_eq!(m.strength, Strength::of(m.score), "{}: {m:?}", c.name);
    assert!((0.0..=1.0).contains(&m.score), "{}: {m:?}", c.name);
    m
}

#[test]
fn plain_and_respelled_titles() {
    use Strength::Strong;
    use TitleMatchKind::{Exact, Romanised};
    use TitleSource::{English, Native, Romaji};
    let cases = [
        // Plain titles, any spelling the shared normaliser folds.
        case(
            "[Example Subs] Example Anime - 03 [1080p].mkv",
            first,
            Exact,
            Some(English),
            Strong,
        ),
        case("Shinsekai Kouro - 03", first, Exact, Some(Romaji), Strong),
        case(
            "Example.Anime.E03.1080p.mkv",
            first,
            Exact,
            Some(English),
            Strong,
        ),
        case("EXAMPLE-ANIME - 03", first, Exact, Some(English), Strong),
        case("サンプルアニメ 第2話", first, Exact, Some(Native), Strong),
        // Romanisation variants.
        case(
            "Shinsekai Koro - 03",
            first,
            Romanised,
            Some(Romaji),
            Strong,
        ),
        case(
            "Shinsekai Kōro - 03",
            first,
            Romanised,
            Some(Romaji),
            Strong,
        ),
        case(
            "Shinsekai Kohro - 03",
            first,
            Romanised,
            Some(Romaji),
            Strong,
        ),
        case(
            "Shin-Sekai Kouro - 03",
            first,
            Romanised,
            Some(Romaji),
            Strong,
        ),
        case("Shinsekaikoro - 03", first, Romanised, Some(Romaji), Strong),
    ];
    for c in &cases {
        check(c);
    }
}

#[test]
fn season_and_kind_words_are_set_aside() {
    use Strength::Strong;
    use TitleMatchKind::{Exact, Romanised, WithoutMarkers};
    use TitleSource::{English, Romaji, Synonym};
    let cases = [
        case(
            "Example Anime S2 - 03",
            second,
            WithoutMarkers,
            Some(English),
            Strong,
        ),
        case(
            "Example Anime 2nd Season - 03",
            second,
            WithoutMarkers,
            Some(English),
            Strong,
        ),
        case(
            "Example Anime II - 03",
            second,
            Exact,
            Some(Synonym(0)),
            Strong,
        ),
        case(
            "Shinsekai Koro Season 2 - 03",
            second,
            Romanised,
            Some(Romaji),
            Strong,
        ),
        // A release with absolute numbers of the second season: the same
        // show; the episode matcher places it.
        case(
            "Example Anime - 27",
            second,
            WithoutMarkers,
            Some(English),
            Strong,
        ),
        case(
            "Example Anime II - 03",
            first,
            WithoutMarkers,
            Some(English),
            Strong,
        ),
        case(
            "Example Anime (TV) - 05",
            first,
            Exact,
            Some(English),
            Strong,
        ),
        case(
            "Gekijouban Example Anime [1080p]",
            film,
            WithoutMarkers,
            Some(English),
            Strong,
        ),
    ];
    for c in &cases {
        check(c);
    }
}

#[test]
fn other_entries_subtitles_and_guards() {
    use Strength::{Dropped, Strong, Weak};
    use TitleMatchKind::{BeforeSubtitle, NoTitle, OtherEntry, Partial, Unrelated};
    use TitleSource::English;
    let cases = [
        // Another entry: weak at best.
        case(
            "Example Anime S3 - 01",
            second,
            OtherEntry,
            Some(English),
            Weak,
        ),
        case(
            "Example Anime 3rd Season - 01",
            second,
            OtherEntry,
            Some(English),
            Weak,
        ),
        case(
            "Example Anime OVA - 02",
            first,
            OtherEntry,
            Some(English),
            Weak,
        ),
        case(
            "Example Anime Movie [1080p]",
            first,
            OtherEntry,
            Some(English),
            Weak,
        ),
        case("Example Anime - 05", film, OtherEntry, Some(English), Weak),
        // A sequel subtitle.
        case(
            "Example Anime S2 - 05",
            arc,
            BeforeSubtitle,
            Some(English),
            Strong,
        ),
        case(
            "Example Anime - 05",
            arc,
            BeforeSubtitle,
            Some(English),
            Weak,
        ),
        // The manga guards still hold.
        case(
            "Example Anime Gaiden - 01",
            first,
            Partial,
            Some(English),
            Weak,
        ),
        case("Example Anima - 01", first, Partial, Some(English), Dropped),
        case("Another Show - 01", first, Unrelated, None, Dropped),
        case("[Example Subs] - 01", first, NoTitle, None, Dropped),
    ];
    for c in &cases {
        check(c);
    }
}

#[test]
fn documented_scores() {
    let score = |w: Work, name: &str| w.score_anime(&parse(name)).score;
    let near = |a: f32, b: f32| (a - b).abs() < 1e-6;
    assert!(near(score(first(), "Example Anime - 01"), 1.0));
    assert!(near(score(second(), "Example Anime S2 - 01"), 0.95));
    assert!(near(score(first(), "Shinsekai Koro - 01"), 0.9));
    assert!(near(score(arc(), "Example Anime S2 - 01"), 0.85));
    assert!(near(score(arc(), "Example Anime - 01"), 0.75));
    assert!(near(score(second(), "Example Anime S3 - 01"), 0.75));
}

#[test]
fn hints_say_what_was_set_aside() {
    let m = second().score_anime(&parse("Example Anime S2 - 03"));
    assert_eq!(
        m.season_hint(),
        Some(SeasonHint {
            start: 2,
            end: 2,
            source: HintSource::Name
        })
    );
    assert_eq!(
        m.work.season,
        Some(SeasonHint {
            start: 2,
            end: 2,
            source: HintSource::Title
        })
    );

    // The parser leaves a numeral in the title: the hint comes from it.
    let m = first().score_anime(&parse("Example Anime II - 03"));
    assert_eq!(parse("Example Anime II - 03").season, None);
    assert_eq!(
        m.season_hint(),
        Some(SeasonHint {
            start: 2,
            end: 2,
            source: HintSource::Title
        })
    );
    assert_eq!(m.work.season, None);

    let m = first().score_anime(&parse("Example Anime S01-S03 [Batch]"));
    assert_eq!(m.season_hint().map(|s| (s.start, s.end)), Some((1, 3)));
    // A range that holds the work's season is not another entry.
    let m = second().score_anime(&parse("Example Anime S01-S03 [Batch]"));
    assert_eq!(m.title.kind, TitleMatchKind::WithoutMarkers);

    let m = film().score_anime(&parse("Gekijouban Example Anime [1080p]"));
    assert_eq!(m.release.marker, Some(Marker::Movie));
    assert_eq!(m.work.marker, Some(Marker::Movie));

    let m = first().score_anime(&parse("Example Anime OVA - 02"));
    assert_eq!(m.release.marker, Some(Marker::Ova));
    assert_eq!(m.work, TitleHints::default());
}

/// Hints of one season, part, year and marker, any of them missing.
fn hints(
    season: Option<u32>,
    part: Option<u32>,
    year: Option<u16>,
    marker: Option<Marker>,
) -> TitleHints {
    TitleHints {
        season: season.map(|n| SeasonHint {
            start: n,
            end: n,
            source: HintSource::Title,
        }),
        part,
        year,
        marker,
    }
}

#[test]
fn title_hints_of_tracker_titles() {
    let season = |n| hints(Some(n), None, None, None);
    let part = |n| hints(None, Some(n), None, None);
    let marker = |m| hints(None, None, None, Some(m));
    let anime = "example anime";
    let native = "サ ン プ ル ア ニ メ";
    let cases = [
        ("Example Anime 2nd Season", anime, season(2)),
        ("Example Anime Second Season", anime, season(2)),
        ("Example Anime Season 3", anime, season(3)),
        ("Example Anime S2", anime, season(2)),
        ("Example Anime III", anime, season(3)),
        ("Example Anime Part 2", anime, part(2)),
        ("Example Anime 2nd Cour", anime, part(2)),
        (
            "Example Anime Season 2 Cour 2",
            anime,
            hints(Some(2), Some(2), None, None),
        ),
        (
            "Example Anime (2019)",
            anime,
            hints(None, None, Some(2019), None),
        ),
        ("Example Anime (TV)", anime, marker(Marker::Tv)),
        ("Example Anime the Movie", anime, marker(Marker::Movie)),
        ("Example Anime OVA", anime, marker(Marker::Ova)),
        ("Example Anime Specials", anime, marker(Marker::Special)),
        ("Example Anime ONA", anime, marker(Marker::Ona)),
        ("サンプルアニメ 第2期", native, season(2)),
        ("劇場版 サンプルアニメ", native, marker(Marker::Movie)),
        // Each hint once, from the end: the second season word stays.
        (
            "Example Anime Season 2 Season 3",
            "example anime season 2",
            season(3),
        ),
        // Before a subtitle.
        (
            "Example Anime 2nd Season: The Second Arc",
            "example anime 2 season the second arc",
            season(2),
        ),
    ];
    for (title, base, expected) in cases {
        assert_eq!(title_hints(title), (base.to_owned(), expected), "{title}");
    }
}

#[test]
fn short_titles_keep_their_words() {
    // A base of one short word would meet too much: nothing is set aside.
    let (base, hints) = title_hints("Kou 2nd Season");
    assert_eq!(base, "kou 2 season");
    assert_eq!(hints, TitleHints::default());
    let kou = work(Some("Kou"), None, &[]);
    // (The parser takes `2nd Season` out of a name's title: here the
    // title itself holds it, as a tracker title would.)
    let m = kou.score_anime(&titled("Kou 2nd Season"));
    assert_eq!(m.strength, Strength::Dropped, "{m:?}");
    // Nor is a short word respelled.
    let m = kou.score_anime(&titled("Ko"));
    assert_eq!(m.title.kind, TitleMatchKind::Unrelated, "{m:?}");
    // A bare number is a season only after two other words.
    assert_eq!(title_hints("Example 2").0, "example 2");
    assert_eq!(title_hints("Example Anime 2").0, "example anime");
    assert_eq!(title_hints("Example Squad 13").0, "example squad 13");
    // Only `the movie` takes the article with it.
    assert_eq!(title_hints("Example Anime the Film").0, "example anime the");
    assert_eq!(title_hints("Gekijouban").0, "gekijouban");
    assert_eq!(title_hints("劇場版").0, "劇 場 版");
    // A title of only markers keeps them.
    assert_eq!(title_hints("The Movie").0, "the movie");
    assert_eq!(title_hints("Season 2").0, "season 2");
}

#[test]
fn one_word_and_contained_titles_stay_weak() {
    let one = work(Some("Example"), None, &[]);
    let m = one.score_anime(&titled("Example Anime"));
    assert_eq!(m.strength, Strength::Dropped, "{m:?}");
    let m = first().score_anime(&titled("Example"));
    assert_eq!(m.strength, Strength::Dropped, "{m:?}");
    let m = first().score_anime(&titled("Example Anime Side Story"));
    assert!(m.score < STRONG, "{m:?}");
}

#[test]
fn particles_and_long_vowels() {
    let w = work(Some("Kimi wo Sagasu Yoru"), None, &[]);
    let m = w.score_anime(&titled("Kimi o Sagasu Yoru"));
    assert_eq!(m.title.kind, TitleMatchKind::Romanised);
    let m = w.score_anime(&titled("Kimi wo Sagasuu Yoru"));
    assert_eq!(m.title.kind, TitleMatchKind::Romanised);
    assert_eq!(romanise("Kyouko wo Sagase"), "kyoko o sagase");
    assert_eq!(romanise("Satoh Ohara"), "sato ohara");
    assert_eq!(romanise("Kuuki Aaru Eeto Oniisan"), "kuki aru eto onisan");
    // A roman numeral left by folding reads as the normaliser reads it.
    assert_eq!(romanise("iiv"), "4");
    // Found by the fixed-point property: `wou` folds to `wo`, read as `o`.
    assert_eq!(romanise("wOu-"), romanise(&romanise("wOu-")));
    assert_eq!(romanise("Kimi wou"), "kimi o");
}

#[test]
fn a_release_with_a_sequel_subtitle() {
    // The release's part before its subtitle names the work's season.
    let m = second().score_anime(&titled("Example Anime 2nd Season: The Second Arc"));
    assert_eq!(m.title.kind, TitleMatchKind::BeforeSubtitle, "{m:?}");
    assert_eq!(m.strength, Strength::Strong, "{m:?}");
    // Before a subtitle, another season is still only weak; the cap does
    // not relabel a score already at it.
    let m = arc().score_anime(&parse("Example Anime S3 - 05"));
    assert_eq!(m.title.kind, TitleMatchKind::BeforeSubtitle, "{m:?}");
    assert_eq!(m.strength, Strength::Weak, "{m:?}");
}

#[test]
fn respelling_counts_for_partial_matches() {
    // Only the work's title is respelled (`kouro`); the release's longer
    // title then shares two of its three words with it.
    let m = first().score_anime(&titled("Shinsekai Koro Gaiden"));
    assert_eq!(m.title.kind, TitleMatchKind::Partial, "{m:?}");
    assert_eq!(m.strength, Strength::Weak, "{m:?}");
    // A short side is never respelled, even against a long one.
    let w = work(Some("Kou Example"), None, &[]);
    let m = w.score_anime(&titled("Ko"));
    assert_eq!(m.title.kind, TitleMatchKind::Unrelated, "{m:?}");
    assert_eq!(m.score, 0.0);
    // Words of other scripts are kept as they are.
    assert_eq!(romanise("漫画 Kouro"), "漫 画 koro");
    assert_eq!(romanise("Kohж Kouro"), "kohж koro");
}

#[test]
fn season_numbers_have_at_most_three_digits() {
    assert_eq!(
        title_hints("Example Anime Season 100")
            .1
            .season
            .map(|s| s.start),
        Some(100)
    );
    assert_eq!(
        title_hints("Example Anime Season 1234").0,
        "example anime season 1234"
    );
    assert_eq!(
        title_hints("Example Anime Season 0").0,
        "example anime season 0"
    );
}

#[test]
fn years_name_entries() {
    let remake = work(None, Some("Example Anime (2019)"), &[]);
    let m = remake.score_anime(&titled("Example Anime 2024"));
    assert_eq!(m.title.kind, TitleMatchKind::OtherEntry, "{m:?}");
    let m = remake.score_anime(&titled("Example Anime"));
    assert_eq!(m.title.kind, TitleMatchKind::WithoutMarkers, "{m:?}");
    assert_eq!(m.work.year, Some(2019));
}

#[test]
fn kinds_and_works_of_the_other_medium() {
    let manga = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Anime"),
            ..Titles::default()
        },
    );
    let m = manga.score_anime(&titled("Example Anime"));
    assert_eq!(m.score, 0.0);
    assert_eq!(m.title.kind, TitleMatchKind::UnsupportedKind);
    let blank = Work::new(MediaKind::Anime, Titles::default());
    assert_eq!(
        blank.score_anime(&titled("Example Anime")).title.kind,
        TitleMatchKind::NoTitle
    );
    // The manga path still refuses anime works.
    let m = first().score(&parser::release::parse("Example Anime v01"));
    assert_eq!(m.title.kind, TitleMatchKind::UnsupportedKind);
}

#[test]
fn ties_keep_the_earlier_title() {
    let w = work(Some("Example Anime"), Some("Example Anime"), &[]);
    assert_eq!(
        w.score_anime(&titled("Example Anime")).title.source,
        Some(TitleSource::Romaji)
    );
}

#[test]
fn hostile_names_are_bounded() {
    let w = second();
    let hostile = [
        "Season ".repeat(200),
        "2nd Season ".repeat(100),
        "ouououou".repeat(130),
        "S2 ".repeat(340),
        "Example Anime ".repeat(80) + "Part 2 Cour 3 (2019) (TV) Movie",
        "劇場版".repeat(110),
        "a-".repeat(520),
    ];
    for name in &hostile {
        let start = Instant::now();
        for _ in 0..10 {
            let m = w.score_anime(&parse(name));
            assert!((0.0..=1.0).contains(&m.score));
            let m = w.score_anime(&titled(name));
            assert!((0.0..=1.0).contains(&m.score));
        }
        // Generous for a debug build on a loaded machine.
        assert!(start.elapsed() < Duration::from_secs(2), "{name}");
    }
}

/// 500 anime release names parsed and scored against a work with 10
/// titles. The M3 budget (< 10 ms) is for a release build: `cargo nextest
/// run --release -p parser --run-ignored only anime_timing`.
#[test]
#[ignore = "timing; run in a release build"]
fn anime_timing() {
    let synonyms: Vec<String> = (0..7)
        .map(|i| format!("Example Anime Alias {i} Season 2"))
        .collect();
    let w = Work::new(
        MediaKind::Anime,
        Titles {
            romaji: Some("Shinsekai Kouro 2nd Season"),
            english: Some("Example Anime Season 2: The Second Arc"),
            native: Some("サンプルアニメ 第2期"),
            synonyms: &synonyms,
        },
    );
    let names: Vec<String> = (0..500)
        .map(|i| {
            let title = ["Example Anime S2", "Shinsekai Koro", "Another Show"][i % 3];
            format!(
                "[Group {}] {title} - {:02} (1080p HEVC) [ABCD1234].mkv",
                i % 7,
                i % 30
            )
        })
        .collect();
    let start = Instant::now();
    let matches: Vec<AnimeMatch> = names.iter().map(|n| w.score_anime(&parse(n))).collect();
    let elapsed = start.elapsed();
    println!(
        "500 anime releases, 10 titles: {elapsed:?}, {}",
        matches.len()
    );
    if !cfg!(debug_assertions) {
        assert!(elapsed < Duration::from_millis(10), "took {elapsed:?}");
    }
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn anime(title: &str) -> Work {
        work(Some(title), None, &[])
    }

    /// Distinct words that start with b to h and end in a consonant, so
    /// none is a roman numeral, a marker or a season word.
    fn words(min: usize) -> impl Strategy<Value = Vec<String>> {
        prop::collection::btree_set("[b-h][a-z]{2,6}[bcdfgkmnprt]", min..6)
            .prop_map(|set| set.into_iter().collect::<Vec<_>>())
            .prop_shuffle()
    }

    /// Words that name a season, part, year or kind.
    fn suffix() -> impl Strategy<Value = String> {
        prop_oneof![
            (2u32..30).prop_map(|n| format!("Season {n}")),
            (2u32..30).prop_map(|n| format!("S{n}")),
            (2u32..30).prop_map(|n| format!("Part {n}")),
            (1950u32..2050).prop_map(|y| format!("({y})")),
            Just("(TV)".to_owned()),
            Just("The Movie".to_owned()),
            Just("OVA".to_owned()),
        ]
    }

    proptest! {
        #[test]
        fn romanising_is_a_fixed_point(title in "\\PC{0,64}") {
            let once = romanise(&title);
            prop_assert_eq!(romanise(&once), once.clone());
        }

        #[test]
        fn romanising_latin_is_a_fixed_point(title in "[a-zA-Z0-9 :'-]{0,64}") {
            let once = romanise(&title);
            prop_assert_eq!(romanise(&once), once.clone());
        }

        #[test]
        fn stripping_a_base_again_changes_nothing(title in words(2), extra in suffix()) {
            let (base, hints) = title_hints(&format!("{} {extra}", title.join(" ")));
            prop_assert_eq!(base.clone(), title.join(" "));
            prop_assert_ne!(hints, TitleHints::default());
            let (again, none) = title_hints(&base);
            prop_assert_eq!(again, base);
            prop_assert_eq!(none, TitleHints::default());
        }

        #[test]
        fn titles_score_symmetrically(
            a in words(1),
            b in words(1),
            sa in prop::option::of(suffix()),
            sb in prop::option::of(suffix()),
        ) {
            let left = format!("{} {}", a.join(" "), sa.unwrap_or_default());
            let right = format!("{} {}", b.join(" "), sb.unwrap_or_default());
            let ab = anime(&right).score_anime(&titled(&left));
            let ba = anime(&left).score_anime(&titled(&right));
            prop_assert!((ab.score - ba.score).abs() < 1e-6, "{:?} {:?}", ab, ba);
            prop_assert_eq!(ab.title.kind, ba.title.kind);
        }

        #[test]
        fn a_marker_never_turns_another_show_into_a_match(
            a in words(2),
            b in words(2),
            extra in suffix(),
        ) {
            prop_assume!(a.iter().all(|w| !b.contains(w)));
            let m = anime(&format!("{} {extra}", b.join(" "))).score_anime(&titled(&a.join(" ")));
            prop_assert_eq!(m.strength, Strength::Dropped);
        }

        #[test]
        fn markers_alone_never_drop_a_match(title in words(2), extra in suffix()) {
            let w = anime(&title.join(" "));
            let m = w.score_anime(&titled(&format!("{} {extra}", title.join(" "))));
            prop_assert!(m.strength >= Strength::Weak, "{:?}", m);
        }

        #[test]
        fn any_input_scores_in_range(name in "\\PC{0,200}", title in "\\PC{0,64}") {
            let m = anime(&title).score_anime(&parse(&name));
            prop_assert!((0.0..=1.0).contains(&m.score));
            prop_assert_eq!(m.strength, Strength::of(m.score));
        }
    }
}
