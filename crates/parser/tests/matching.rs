// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Matching releases to a work. Every title here is made up.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use domain::library::MediaKind;
use parser::manga::{Kind, Number, NumberRange};
use parser::matching::{
    Coverage, Holdings, Match, Ownership, STRONG, Strength, TitleMatchKind, TitleSource, Titles,
    Unit, WEAK, Work, group_by_coverage,
};
use parser::release::{ReleaseName, Tag, parse};

fn n(whole: u32) -> Number {
    Number::whole(whole)
}

fn range(start: u32, end: u32) -> NumberRange {
    NumberRange {
        start: n(start),
        end: n(end),
    }
}

fn example_work() -> Work {
    Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Manga"),
            english: Some("The Example: Second Light"),
            native: Some("サンプル漫画"),
            synonyms: &["Example Tale".to_owned()],
        },
    )
}

fn titled(title: &str) -> ReleaseName {
    ReleaseName {
        title: Some(title.to_owned()),
        ..ReleaseName::default()
    }
}

struct Case {
    name: &'static str,
    kind: TitleMatchKind,
    source: Option<TitleSource>,
    strength: Strength,
}

const fn case(
    name: &'static str,
    kind: TitleMatchKind,
    source: Option<TitleSource>,
    strength: Strength,
) -> Case {
    Case {
        name,
        kind,
        source,
        strength,
    }
}

#[test]
fn release_names_against_one_work() {
    use Strength::{Dropped, Strong, Weak};
    use TitleMatchKind::{
        BeforeSubtitle, Exact, NoTitle, Partial, Reordered, Unrelated, WithKindWords,
    };
    use TitleSource::{English, Native, Romaji, Synonym};
    let cases = [
        case(
            "[Group A] Example Manga v01-05 (Digital)",
            Exact,
            Some(Romaji),
            Strong,
        ),
        case("EXAMPLE_MANGA v03", Exact, Some(Romaji), Strong),
        case("Ｅｘａｍｐｌｅ Ｍａｎｇａ v01", Exact, Some(Romaji), Strong),
        case("Example-Manga v01", Exact, Some(Romaji), Strong),
        case("Example.Manga.v01.cbz", Exact, Some(Romaji), Strong),
        case(
            "Example Manga Side Story c01",
            WithKindWords,
            Some(Romaji),
            Weak,
        ),
        case("Example Manga Omake v02", Exact, Some(Romaji), Strong),
        case("Example Manga One-Shot", WithKindWords, Some(Romaji), Weak),
        case("サンプル漫画 番外編", WithKindWords, Some(Native), Weak),
        case(
            "The Example - Second Light v02",
            Exact,
            Some(English),
            Strong,
        ),
        case("the example second light v02", Exact, Some(English), Strong),
        case("サンプル漫画 第1巻", Exact, Some(Native), Strong),
        case("Example Tale c010", Exact, Some(Synonym(0)), Strong),
        case("Manga Example v01", Reordered, Some(Romaji), Strong),
        case("Example Manga Gaiden v01", Partial, Some(Romaji), Weak),
        case("Example Manga II v01", Partial, Some(Romaji), Weak),
        case("The Example v01", BeforeSubtitle, Some(English), Weak),
        case("サンプル漫画外伝 第1巻", Partial, Some(Native), Weak),
        // "The Example" before its subtitle, without the article.
        case("Example v01", BeforeSubtitle, Some(English), Weak),
        case("Examples Manga v01", Partial, Some(Romaji), Dropped),
        case("Sample Manga v01", Partial, Some(Romaji), Dropped),
        case("Another Story v01", Unrelated, None, Dropped),
        case("v01-05", NoTitle, None, Dropped),
    ];
    let work = example_work();
    for c in cases {
        let m = work.score(&parse(c.name));
        assert_eq!(m.title.kind, c.kind, "{}: {m:?}", c.name);
        assert_eq!(m.title.source, c.source, "{}: {m:?}", c.name);
        assert_eq!(m.strength, c.strength, "{}: {m:?}", c.name);
        assert!((0.0..=1.0).contains(&m.score), "{}: {m:?}", c.name);
    }
}

#[test]
fn reasons_carry_coverage_and_tags() {
    let work = example_work();
    let m = work.score(&parse("[Group A] Example Manga v01-05 + Extras (Digital)"));
    assert!((m.score - 1.0).abs() < f32::EPSILON);
    assert_eq!(m.coverage.volumes, Some(range(1, 5)));
    assert_eq!(m.coverage.chapters, None);
    assert_eq!(m.coverage.kind, Kind::Regular);
    assert_eq!(m.tags, vec![Tag::Digital, Tag::Extras]);
    assert!(m.has_extras());

    let side = work.score(&parse("Example Manga Side Story c01"));
    assert_eq!(side.coverage.kind, Kind::Extra);
    assert!(side.has_extras());

    let plain = work.score(&parse("Example Manga v01"));
    assert!(!plain.has_extras());
}

#[test]
fn scores_follow_the_documented_values() {
    let work = example_work();
    let score = |name: &str| work.score(&titled(name)).score;
    let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
    assert!(close(score("Example Manga"), 1.0));
    assert!(close(score("Manga Example"), 0.9));
    assert!(close(score("Example Manga Gaiden"), 0.6));
    assert!(close(score("The Example"), 0.75));
    assert!(close(score("Example"), 0.75));
    assert!(close(score("Example Story"), 0.3));
    assert!(close(score("Example Second Light"), 0.95));
    assert!(close(score("Example Manga Omake"), 1.0));
    assert!(close(score("Example Manga Side Story"), 0.75));
    assert!(close(score("Example Tale: A Subtitle"), 0.75));
}

#[test]
fn season_numbers_fold() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Manga 2nd Season"),
            english: Some("Example Manga Part 3"),
            ..Titles::default()
        },
    );
    let m = work.score(&titled("Example Manga Season II"));
    assert_eq!(m.title.kind, TitleMatchKind::Reordered);
    assert_eq!(m.strength, Strength::Strong);
    let m = work.score(&titled("EXAMPLE MANGA PART Ⅲ"));
    assert_eq!(m.title.kind, TitleMatchKind::Exact);
    let m = work.score(&titled("Example Manga Part 03"));
    assert_eq!(m.title.kind, TitleMatchKind::Exact);
}

#[test]
fn ampersand_and_apostrophes_fold() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            english: Some("The Keeper's Example & Sample"),
            ..Titles::default()
        },
    );
    let m = work.score(&titled("The Keepers Example and Sample"));
    assert_eq!(m.title.kind, TitleMatchKind::Exact);
    let m = work.score(&titled("The Keeper\u{2019}s Example & Sample"));
    assert_eq!(m.title.kind, TitleMatchKind::Exact);
}

#[test]
fn a_short_work_title_does_not_match_longer_releases() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example"),
            ..Titles::default()
        },
    );
    for name in [
        "Example Manga",
        "Example Manga Gaiden",
        "The Example of Another Story",
        "Examples",
        "Counterexample",
    ] {
        let m = work.score(&titled(name));
        assert!(m.score < STRONG, "{name}: {m:?}");
    }
    for name in ["Example Manga Gaiden", "The Example of Another Story"] {
        assert_eq!(
            work.score(&titled(name)).strength,
            Strength::Dropped,
            "{name}"
        );
    }
}

#[test]
fn before_subtitle_is_never_strong() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            english: Some("Example: A Very Long Subtitle Of Many Words"),
            ..Titles::default()
        },
    );
    let m = work.score(&titled("Example"));
    assert_eq!(m.title.kind, TitleMatchKind::BeforeSubtitle);
    assert_eq!(m.strength, Strength::Weak);
}

#[test]
fn works_without_titles_and_anime_score_zero() {
    let empty = Work::new(MediaKind::Manga, Titles::default());
    let m = empty.score(&titled("Example Manga"));
    assert_eq!((m.score, m.title.kind), (0.0, TitleMatchKind::NoTitle));

    let blank = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("  ...  "),
            native: Some("\u{200b}"),
            ..Titles::default()
        },
    );
    assert_eq!(
        blank.score(&titled("Example")).title.kind,
        TitleMatchKind::NoTitle
    );

    let anime = Work::new(
        MediaKind::Anime,
        Titles {
            romaji: Some("Example Manga"),
            ..Titles::default()
        },
    );
    let m = anime.score(&titled("Example Manga"));
    assert_eq!(m.score, 0.0);
    assert_eq!(m.title.kind, TitleMatchKind::UnsupportedKind);
}

#[test]
fn ties_keep_the_earlier_title() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Manga"),
            english: Some("Example Manga"),
            ..Titles::default()
        },
    );
    assert_eq!(
        work.score(&titled("Example Manga")).title.source,
        Some(TitleSource::Romaji)
    );
}

#[test]
fn groups_by_what_releases_cover() {
    let work = example_work();
    let names = [
        "[Group A] Example Manga v01-05 (Digital)",
        "Example Manga v06",
        "[Group B] Example Manga Gaiden v01-05",
        "[Group C] Example Manga v01-05 + Extras",
        "Sample Manga v01-05",
        "Manga Example v06",
        "Example Manga Side Story v06",
    ];
    let matches: Vec<Match> = names.iter().map(|name| work.score(&parse(name))).collect();
    let groups = group_by_coverage(&matches);
    let items: Vec<Vec<usize>> = groups.iter().map(|g| g.items.clone()).collect();
    // v01-05 (best 1.0, starts at 1), v06 (1.0, starts at 6), the v06
    // extra (0.75, its own kind). Within a group, best first; the dropped
    // "Sample Manga" is left out.
    assert_eq!(items, vec![vec![0, 3, 2], vec![1, 5], vec![6]]);
    assert_eq!(groups[0].coverage.volumes, Some(range(1, 5)));
    assert_eq!(groups[2].coverage.kind, Kind::Extra);
    assert!(groups.iter().all(|g| g.best >= WEAK));
}

#[test]
fn groups_order_weaker_groups_last() {
    let work = example_work();
    let names = [
        "Example Manga Gaiden v01",
        "Example Manga v09",
        "Example Manga",
    ];
    let matches: Vec<Match> = names.iter().map(|name| work.score(&parse(name))).collect();
    let groups = group_by_coverage(&matches);
    let items: Vec<Vec<usize>> = groups.iter().map(|g| g.items.clone()).collect();
    // Best first; between equals, a numbered group before an unknown one.
    assert_eq!(items, vec![vec![1], vec![2], vec![0]]);
    assert!(groups[1].coverage.is_unknown());
}

fn holdings(volumes: &[u32], chapters: &[u32]) -> Holdings {
    Holdings {
        volumes: volumes.iter().copied().map(n).collect(),
        chapters: chapters.iter().copied().map(n).collect(),
    }
}

fn volumes(r: NumberRange) -> Coverage {
    Coverage {
        volumes: Some(r),
        ..Coverage::default()
    }
}

#[test]
fn library_comparison() {
    let lib = holdings(&[1, 2, 3, 7], &[10, 11]);

    let c = lib.compare(&volumes(range(1, 5)));
    assert_eq!(c.ownership, Ownership::PartlyNew);
    assert_eq!(c.unit, Some(Unit::Volumes));
    assert_eq!(c.total, 5);
    assert_eq!(c.owned, vec![n(1), n(2), n(3)]);
    assert_eq!(c.missing, vec![range(4, 5)]);

    let c = lib.compare(&volumes(range(2, 9)));
    assert_eq!(c.owned, vec![n(2), n(3), n(7)]);
    assert_eq!(c.missing, vec![range(4, 6), range(8, 9)]);

    assert_eq!(
        lib.compare(&volumes(range(1, 3))).ownership,
        Ownership::Owned
    );
    assert_eq!(lib.compare(&volumes(range(8, 8))).ownership, Ownership::New);

    let chapters = Coverage {
        chapters: Some(range(10, 12)),
        ..Coverage::default()
    };
    let c = lib.compare(&chapters);
    assert_eq!(
        (c.ownership, c.unit),
        (Ownership::PartlyNew, Some(Unit::Chapters))
    );
    assert_eq!(c.missing, vec![range(12, 12)]);

    // A volume decides over a chapter.
    let both = Coverage {
        volumes: Some(range(3, 3)),
        chapters: Some(range(20, 20)),
        ..Coverage::default()
    };
    assert_eq!(lib.compare(&both).ownership, Ownership::Owned);

    // An unmarked range is taken for volumes.
    let unmarked = Coverage {
        unmarked: Some(range(1, 2)),
        ..Coverage::default()
    };
    let c = lib.compare(&unmarked);
    assert_eq!(
        (c.ownership, c.unit),
        (Ownership::Owned, Some(Unit::Volumes))
    );

    let c = lib.compare(&Coverage::default());
    assert_eq!(
        (c.ownership, c.unit, c.total),
        (Ownership::Unknown, None, 0)
    );
}

#[test]
fn library_comparison_with_fractions() {
    let half = |whole: u32| Number {
        whole,
        thousandths: 500,
    };
    let mut lib = holdings(&[2], &[]);
    lib.volumes.insert(half(1));
    lib.volumes.insert(half(2));

    // 1.5 to 3.5: 1.5, 2, 3, 3.5. The library's 2.5 is not covered.
    let r = NumberRange {
        start: half(1),
        end: half(3),
    };
    let c = lib.compare(&volumes(r));
    assert_eq!(c.total, 4);
    assert_eq!(c.owned, vec![half(1), n(2)]);
    assert_eq!(c.missing, vec![range(3, 3), NumberRange::single(half(3))]);
    assert_eq!(c.ownership, Ownership::PartlyNew);

    let single = NumberRange::single(half(2));
    assert_eq!(lib.compare(&volumes(single)).ownership, Ownership::Owned);
    assert_eq!(lib.compare(&volumes(single)).total, 1);
}

#[test]
fn library_comparison_of_huge_ranges_is_cheap() {
    let lib = holdings(&[1, u32::MAX], &[]);
    let start = Instant::now();
    let c = lib.compare(&volumes(range(0, u32::MAX)));
    assert!(start.elapsed() < Duration::from_millis(50));
    assert_eq!(c.total, u64::from(u32::MAX) + 1);
    assert_eq!(c.owned, vec![n(1), n(u32::MAX)]);
    assert_eq!(c.missing, vec![range(0, 0), range(2, u32::MAX - 1)]);
}

#[test]
fn library_numbers_convert_from_domain() {
    let have: BTreeSet<Number> = [10_000, 10_500]
        .into_iter()
        .map(|t| domain::library::Number::from_thousandths(t).into())
        .collect();
    let lib = Holdings {
        volumes: have,
        chapters: BTreeSet::new(),
    };
    assert_eq!(
        lib.compare(&volumes(range(10, 10))).ownership,
        Ownership::Owned
    );
}

/// 500 release names scored against a work with 4 titles. The budget is
/// for a release build: `cargo nextest run --release -p parser
/// --run-ignored only timing`. Ignored by default, because a debug build
/// on a loaded machine is not a stable measure.
#[test]
#[ignore = "timing; run in a release build"]
fn timing() {
    let synonyms = ["Example Tale".to_owned()];
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Manga"),
            english: Some("The Example: Second Light"),
            native: Some("サンプル漫画"),
            synonyms: &synonyms,
        },
    );
    let releases: Vec<ReleaseName> = (0..500)
        .map(|i| {
            let title = [
                "Example Manga",
                "Example Manga Gaiden",
                "Another Story Here",
            ][i % 3];
            parse(&format!(
                "[Group {}] {title} v{:02}-{:02} (Digital)",
                i % 7,
                i % 90,
                i % 90 + 5
            ))
        })
        .collect();
    let start = Instant::now();
    let matches: Vec<Match> = releases.iter().map(|r| work.score(r)).collect();
    let groups = group_by_coverage(&matches);
    let elapsed = start.elapsed();
    println!(
        "500 releases, 4 titles: {elapsed:?}, {} groups",
        groups.len()
    );
    if !cfg!(debug_assertions) {
        assert!(elapsed < Duration::from_millis(5), "took {elapsed:?}");
    }
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn work_of(title: &str) -> Work {
        Work::new(
            MediaKind::Manga,
            Titles {
                romaji: Some(title),
                ..Titles::default()
            },
        )
    }

    /// Distinct words that start with a to h, so none is a roman numeral.
    fn words() -> impl Strategy<Value = Vec<String>> {
        words_from(1)
    }

    /// As [`words`], at least `min` of them. Generated rather than
    /// filtered with `prop_assume!`: a filter that rejects one case in
    /// five aborts a long run once proptest's global reject limit is hit.
    fn words_from(min: usize) -> impl Strategy<Value = Vec<String>> {
        prop::collection::btree_set("[a-h][a-z]{2,7}", min..6)
            .prop_map(|set| set.into_iter().collect::<Vec<_>>())
            .prop_shuffle()
    }

    proptest! {
        #[test]
        fn replacing_words_never_raises_the_score(title in words()) {
            let work = work_of(&title.join(" "));
            let mut last = f32::INFINITY;
            for k in 0..=title.len() {
                let mut release = title.clone();
                for (j, word) in release.iter_mut().take(k).enumerate() {
                    // Starts with z: never one of the title's words.
                    *word = format!("zz{}", char::from(b'a' + u8::try_from(j).unwrap()));
                }
                let m = work.score(&titled(&release.join(" ")));
                if k == 0 {
                    prop_assert_eq!(m.title.kind, TitleMatchKind::Exact);
                    prop_assert!((m.score - 1.0).abs() < f32::EPSILON);
                } else {
                    prop_assert!(m.score < 1.0);
                }
                prop_assert!(m.score <= last, "k = {}: {} > {}", k, m.score, last);
                last = m.score;
            }
            prop_assert!(last < WEAK);
        }

        #[test]
        fn extra_words_never_raise_the_score(title in words(), extra in 1usize..6) {
            let work = work_of(&title.join(" "));
            let mut last = f32::INFINITY;
            for k in 0..=extra {
                let mut release = title.clone();
                release.extend((0..k).map(|j| format!("zz{}", char::from(b'a' + u8::try_from(j).unwrap()))));
                let m = work.score(&titled(&release.join(" ")));
                prop_assert!(m.score <= last);
                if k > 0 {
                    prop_assert_ne!(m.title.kind, TitleMatchKind::Exact);
                    prop_assert!(m.score < STRONG);
                }
                last = m.score;
            }
        }

        #[test]
        fn exact_beats_reordered_beats_partial(title in words_from(2)) {
            let work = work_of(&title.join(" "));
            let exact = work.score(&titled(&title.join(" "))).score;
            let mut reversed = title.clone();
            reversed.reverse();
            let reordered = work.score(&titled(&reversed.join(" "))).score;
            let partial = work.score(&titled(&title[1..].join(" "))).score;
            prop_assert!(exact > reordered);
            prop_assert!(reordered > partial);
        }

        #[test]
        fn case_and_width_do_not_matter(title in words()) {
            let work = work_of(&title.join(" "));
            let upper = title.join("_").to_uppercase();
            let wide: String = title
                .join(" ")
                .chars()
                .map(|c| char::from_u32(u32::from(c) + 0xfee0).filter(|_| c != ' ').unwrap_or(c))
                .collect();
            for release in [upper, wide] {
                let m = work.score(&titled(&release));
                prop_assert_eq!(m.title.kind, TitleMatchKind::Exact, "{}", release);
            }
        }

        #[test]
        fn unrelated_titles_stay_below_the_threshold(
            title in words(),
            other in prop::collection::vec("[j-q][a-z]{2,7}", 1..6),
        ) {
            // Disjoint first letters: no word in common.
            let work = work_of(&title.join(" "));
            let m = work.score(&titled(&other.join(" ")));
            prop_assert!(m.score < WEAK);
            prop_assert_eq!(m.strength, Strength::Dropped);
        }

        #[test]
        fn any_input_scores_in_range(
            titles in prop::collection::vec(any::<String>(), 0..5),
            name in any::<String>(),
        ) {
            let work = Work::new(
                MediaKind::Manga,
                Titles {
                    romaji: titles.first().map(String::as_str),
                    english: titles.get(1).map(String::as_str),
                    native: titles.get(2).map(String::as_str),
                    synonyms: titles.get(3..).unwrap_or_default(),
                },
            );
            let m = work.score(&parse(&name));
            prop_assert!(m.score.is_finite());
            prop_assert!((0.0..=1.0).contains(&m.score));
            prop_assert_eq!(m.strength, Strength::of(m.score));
            let direct = work.score(&titled(&name));
            prop_assert!((0.0..=1.0).contains(&direct.score));
        }

        #[test]
        fn groups_partition_the_shown_matches(names in prop::collection::vec(
            "(Example Manga|Example Manga Gaiden|Manga Example|Sample) v0[1-4](-0[5-9])?",
            0..20,
        )) {
            let work = example_work();
            let matches: Vec<Match> = names.iter().map(|name| work.score(&parse(name))).collect();
            let groups = group_by_coverage(&matches);
            let mut seen: Vec<usize> = groups.iter().flat_map(|g| g.items.clone()).collect();
            seen.sort_unstable();
            let shown: Vec<usize> = (0..matches.len())
                .filter(|&i| matches[i].strength != Strength::Dropped)
                .collect();
            prop_assert_eq!(seen, shown);
            for g in &groups {
                for &i in &g.items {
                    prop_assert_eq!(matches[i].coverage, g.coverage);
                }
                prop_assert!(g.items.windows(2).all(|w| matches[w[0]].score >= matches[w[1]].score));
            }
            prop_assert!(groups.windows(2).all(|w| w[0].best >= w[1].best));
        }

        #[test]
        fn comparison_accounts_for_every_number(
            have in prop::collection::btree_set(0u32..40, 0..20),
            start in 0u32..30,
            len in 0u32..20,
        ) {
            let lib = Holdings {
                volumes: have.iter().copied().map(n).collect(),
                chapters: BTreeSet::new(),
            };
            let c = lib.compare(&volumes(range(start, start + len)));
            let missing: u64 = c
                .missing
                .iter()
                .map(|r| u64::from(r.end.whole - r.start.whole) + 1)
                .sum();
            prop_assert_eq!(c.owned.len() as u64 + missing, c.total);
            prop_assert_eq!(c.total, u64::from(len) + 1);
            let expected: Vec<Number> = have
                .range(start..=start + len)
                .copied()
                .map(n)
                .collect();
            prop_assert_eq!(&c.owned, &expected);
            let ownership = match expected.len() as u64 {
                0 => Ownership::New,
                k if k == c.total => Ownership::Owned,
                _ => Ownership::PartlyNew,
            };
            prop_assert_eq!(c.ownership, ownership);
        }
    }
}

#[test]
fn kana_middle_dots_separate_words() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            native: Some("サンプル・漫画"),
            ..Titles::default()
        },
    );
    for name in [
        "サンプル漫画 第1巻",
        "サンプル・漫画 第1巻",
        "サンプル･漫画 第1巻",
    ] {
        let m = work.score(&parse(name));
        assert_eq!(m.title.kind, TitleMatchKind::Exact, "{name}: {m:?}");
    }
}

#[test]
fn marks_stay_inside_their_word() {
    // Thai tone marks are marks, not letters: they must not split a word
    // that the script writes without spaces.
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            native: Some("ไม่มีชื่อ"),
            ..Titles::default()
        },
    );
    assert_eq!(parser::matching::normalise("ไม่มีชื่อ").split(' ').count(), 1);
    assert_eq!(
        work.score(&titled("ไม่มีชื่อ")).title.kind,
        TitleMatchKind::Exact
    );
}

#[test]
fn accents_fold() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Exämple Shōjo"),
            ..Titles::default()
        },
    );
    for name in [
        "Example Shojo v01",
        "EXAMPLE SHOJO v01",
        "Exa\u{308}mple Sho\u{304}jo v01",
    ] {
        let m = work.score(&parse(name));
        assert_eq!(m.title.kind, TitleMatchKind::Exact, "{name}: {m:?}");
    }
}

#[test]
fn a_leading_article_may_be_left_out() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            english: Some("The Example Manga"),
            synonyms: &["Blue".to_owned()],
            ..Titles::default()
        },
    );
    for name in ["Example Manga v01", "The Blue v01"] {
        let m = work.score(&parse(name));
        assert_eq!(
            m.title.kind,
            TitleMatchKind::WithoutArticle,
            "{name}: {m:?}"
        );
        assert_eq!(m.strength, Strength::Strong, "{name}: {m:?}");
        assert!(m.score < 1.0);
    }
    // Only a leading article, and never the whole title.
    assert_eq!(
        work.score(&titled("Example The Manga")).title.kind,
        TitleMatchKind::Reordered
    );
    assert!(work.score(&titled("The")).score < WEAK);
}

#[test]
fn a_release_with_a_subtitle_the_work_lacks_is_weak() {
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some("Example Manga"),
            ..Titles::default()
        },
    );
    for name in [
        "Example Manga: Second Light v01",
        "Example Manga - Second Light v01",
    ] {
        let m = work.score(&parse(name));
        assert_eq!(
            m.title.kind,
            TitleMatchKind::BeforeSubtitle,
            "{name}: {m:?}"
        );
        assert_eq!(m.strength, Strength::Weak, "{name}: {m:?}");
    }
}

#[test]
fn extras_of_the_work_are_not_capped() {
    // Extras words belong to the work, whatever follows them: `Omake`
    // with or without a number scores the same. Side stories, specials
    // and one-shots are usually works of their own and stay weak.
    let work = example_work();
    for name in [
        "Example Manga Omake",
        "Example Manga Extras",
        "Example Manga Bonus",
        "サンプル漫画 おまけ",
    ] {
        let m = work.score(&parse(name));
        assert_eq!(m.strength, Strength::Strong, "{name}: {m:?}");
        assert!(m.has_extras(), "{name}: {m:?}");
    }
    for name in [
        "Example Manga Side Story",
        "Example Manga Special",
        "Example Manga One-Shot",
        "Example Manga Side Story Extras",
        "サンプル漫画 番外編",
    ] {
        let m = work.score(&parse(name));
        assert_eq!(m.strength, Strength::Weak, "{name}: {m:?}");
    }
}

#[test]
fn a_chapter_only_library_compares_chapters() {
    let lib = holdings(&[], &[1, 2, 3]);
    let unmarked = Coverage {
        unmarked: Some(range(1, 3)),
        ..Coverage::default()
    };
    let c = lib.compare(&unmarked);
    assert_eq!(
        (c.ownership, c.unit),
        (Ownership::Owned, Some(Unit::Chapters))
    );
    let both = Coverage {
        volumes: Some(range(1, 1)),
        chapters: Some(range(1, 3)),
        ..Coverage::default()
    };
    let c = lib.compare(&both);
    assert_eq!(
        (c.ownership, c.unit),
        (Ownership::Owned, Some(Unit::Chapters))
    );
    // A volume-only release still compares volumes: nothing to go on.
    let c = lib.compare(&volumes(range(1, 1)));
    assert_eq!((c.ownership, c.unit), (Ownership::New, Some(Unit::Volumes)));
    // With volumes in the library, the old rule holds.
    let lib = holdings(&[1], &[1, 2, 3]);
    assert_eq!(lib.compare(&unmarked).unit, Some(Unit::Volumes));
    assert_eq!(lib.compare(&both).unit, Some(Unit::Volumes));
}

#[test]
fn hand_built_release_titles_are_cut() {
    let work = example_work();
    let long = format!("Example Manga{}", " word".repeat(100_000));
    let start = Instant::now();
    let m = work.score(&titled(&long));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(m.strength, Strength::Dropped);
    let title = "Example Manga ".repeat(800);
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some(&title),
            ..Titles::default()
        },
    );
    let m = work.score(&parse(&format!("{title} v01")));
    assert!((0.0..=1.0).contains(&m.score));
}

#[test]
fn strength_thresholds_are_inclusive() {
    assert_eq!(Strength::of(STRONG), Strength::Strong);
    assert_eq!(Strength::of(WEAK), Strength::Weak);
    assert_eq!(Strength::of(WEAK - 0.001), Strength::Dropped);
    assert_eq!(Strength::of(f32::NAN), Strength::Dropped);
}

#[test]
fn before_subtitle_is_a_floor_not_a_ceiling() {
    // Nine of ten words: 0.81 by Jaccard, above the 0.75 floor.
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            english: Some("Alpha Bravo Charlie Delta Echo Foxtrot Golf Hotel India: Juliet"),
            ..Titles::default()
        },
    );
    let m = work.score(&titled(
        "Alpha Bravo Charlie Delta Echo Foxtrot Golf Hotel India",
    ));
    assert_eq!(m.title.kind, TitleMatchKind::Partial);
    assert!((m.score - 0.81).abs() < 1e-6, "{m:?}");
}

#[test]
fn only_the_first_bytes_of_long_titles_count() {
    let long = "Example Manga ".repeat(100);
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: Some(&format!("{long}Ending One")),
            ..Titles::default()
        },
    );
    let m = work.score(&titled(&format!("{long}Ending Two")));
    assert_eq!(m.title.kind, TitleMatchKind::Exact);
}

#[test]
fn an_empty_library_compares_volumes() {
    let unmarked = Coverage {
        unmarked: Some(range(1, 2)),
        ..Coverage::default()
    };
    let c = Holdings::default().compare(&unmarked);
    assert_eq!((c.ownership, c.unit), (Ownership::New, Some(Unit::Volumes)));
}

#[test]
fn numbered_groups_come_before_unknown_ones_in_any_input_order() {
    let work = example_work();
    let matches: Vec<Match> = ["Example Manga", "Example Manga v09"]
        .iter()
        .map(|name| work.score(&parse(name)))
        .collect();
    let groups = group_by_coverage(&matches);
    let items: Vec<Vec<usize>> = groups.iter().map(|g| g.items.clone()).collect();
    assert_eq!(items, vec![vec![1], vec![0]]);
}
