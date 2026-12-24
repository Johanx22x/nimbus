// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Release-name parsing. Every title and group here is made up.

use std::time::{Duration, Instant};

use parser::manga::{Confidence, Kind, Number, NumberRange, Parsed, parse_name};
use parser::release::{Language, MAX_GROUP, MAX_INPUT, ReleaseName, Tag, parse};

fn n(whole: u32) -> Number {
    Number::whole(whole)
}

fn range(start: u32, end: u32) -> NumberRange {
    NumberRange {
        start: n(start),
        end: n(end),
    }
}

fn volumes(name: &str) -> Option<NumberRange> {
    parse(name).volume.map(|p| p.range)
}

fn chapters(name: &str) -> Option<NumberRange> {
    parse(name).chapter.map(|p| p.range)
}

/// Every name shape `tests/manga.rs` checks, without an extension.
const MANGA_SHAPES: &[&str] = &[
    "Paper Lantern v01",
    "Paper Lantern Vol. 1",
    "Paper Lantern Vol.12",
    "Paper Lantern Volume 01",
    "Paper_Lantern_vol_3",
    "Paper Lantern v2",
    "PAPER LANTERN V07",
    "Paper Lantern c001",
    "Paper Lantern ch. 12.5",
    "Paper Lantern Chapter 3",
    "Paper Lantern Ch.045",
    "Paper Lantern Chap 7",
    "Paper Lantern #12",
    "Paper Lantern c5",
    "Paper Lantern v03 c012",
    "Paper Lantern v01c003",
    "Paper Lantern - Vol. 2 Chapter 10.5 - The Ferry",
    "Paper Lantern c001-010",
    "Paper Lantern c001-c010",
    "Paper Lantern Ch. 1 - 5",
    "Paper Lantern v01-03",
    "Paper Lantern Vol. 1~3",
    "Paper Lantern c010-001",
    "紙の灯籠 第1巻",
    "紙の灯籠 第12話",
    "紙の灯籠 第十二巻",
    "紙の灯籠 第1-3話",
    "紙の灯籠 十二巻",
    "紙の灯籠 第2巻 第15話",
    "もう一回 第3巻",
    "Paper Lantern 012",
    "Station 9 - 014",
    "001-010",
    "Revolver 2",
    "The Archive v2ray",
    "Vol. 1.5",
    "Paper Lantern v04 (2019) [1080]",
];

#[test]
fn numbers_match_the_file_name_parser_on_every_shape() {
    for shape in MANGA_SHAPES {
        let file = parse_name(shape);
        for wrapped in [
            (*shape).to_owned(),
            format!("[Group A] {shape}"),
            format!("{shape} [Group A]"),
            format!("[Group A] {shape} (Digital)"),
            format!("(Group A) {shape} (Colour) [Group B]"),
        ] {
            let release = parse(&wrapped);
            assert_eq!(release.volume, file.volume, "volume of {wrapped:?}");
            assert_eq!(release.chapter, file.chapter, "chapter of {wrapped:?}");
            assert_eq!(release.unmarked, file.unmarked, "unmarked of {wrapped:?}");
            assert_eq!(release.title, file.title, "title of {wrapped:?}");
        }
    }
}

#[test]
fn groups_at_either_end() {
    let leading = parse("[Group A] Sample Title v01");
    assert_eq!(leading.group.as_deref(), Some("Group A"));
    assert_eq!(leading.title.as_deref(), Some("Sample Title"));

    let trailing = parse("Sample Title v01 (Digital) [Group A]");
    assert_eq!(trailing.group.as_deref(), Some("Group A"));
    assert_eq!(trailing.tags, vec![Tag::Digital]);

    let parentheses = parse("Sample Title v02 (Group B)");
    assert_eq!(parentheses.group.as_deref(), Some("Group B"));

    // The leading group wins over a trailing one.
    let both = parse("[Group A] Sample Title v01 [Group B]");
    assert_eq!(both.group.as_deref(), Some("Group A"));

    // A tag bracket first is skipped, the group after it is kept.
    let after_tags = parse("(Digital) [Group A] Sample Title v01");
    assert_eq!(after_tags.group.as_deref(), Some("Group A"));
    assert_eq!(after_tags.tags, vec![Tag::Digital]);

    let japanese = parse("【Group C】紙の灯籠 第1巻");
    assert_eq!(japanese.group.as_deref(), Some("Group C"));
    assert_eq!(japanese.volume.map(|p| p.range), Some(range(1, 1)));

    let full_width = parse("［Group A］ Sample Title v03");
    assert_eq!(full_width.group.as_deref(), Some("Group A"));
}

#[test]
fn brackets_that_are_not_groups() {
    // Years, sizes, formats and tags only.
    for name in [
        "Sample Title v01 (2021)",
        "Sample Title v01 [1.2 GB]",
        "Sample Title v01 (Digital) (HQ)",
        "Sample Title v01 [v01-05 + Extras]",
        "Sample Title v01 [CBZ, 1080p]",
        "Sample Title v01 []",
    ] {
        assert_eq!(parse(name).group, None, "{name:?}");
    }
    // A bracket in the middle is never the group.
    assert_eq!(parse("Sample Title (Group A) v01 x").group, None);
    // Nor one longer than a group can be.
    let long = format!("[{}] Sample Title v01", "Group ".repeat(20));
    assert!(long.chars().count() > MAX_GROUP);
    assert_eq!(parse(&long).group, None);
}

#[test]
fn tags() {
    let name = parse("[Group A] Sample Title v01-12 Complete (Digital) (Colour) + Extras");
    assert_eq!(
        name.tags,
        vec![Tag::Digital, Tag::Colour, Tag::Complete, Tag::Extras]
    );
    assert!(name.has(Tag::Complete));
    assert!(!name.has(Tag::Batch));
    assert_eq!(name.kind, Kind::Regular);

    assert_eq!(
        parse("Sample Title c001-120 (Batch) (Scans)").tags,
        vec![Tag::Scan, Tag::Batch]
    );
    // Tag words right before a volume or chapter marker are tags.
    let omnibus = parse("Sample Title Omnibus Vol. 1-3 [Colored]");
    assert_eq!(omnibus.tags, vec![Tag::Colour, Tag::Omnibus]);
    assert_eq!(omnibus.title.as_deref(), Some("Sample Title"));
    assert_eq!(
        parse("The Complete Atlas v01").tags,
        Vec::<Tag>::new(),
        "a tag word in the title is not a tag"
    );
    // Tag words in the group are the group's.
    let group = parse("[Digital Group] Sample Title v01");
    assert_eq!(group.group.as_deref(), Some("Digital Group"));
    assert_eq!(group.tags, Vec::<Tag>::new());
}

#[test]
fn tag_words_right_before_the_first_marker() {
    let complete = parse("[Group A] Sample Title Complete v01-10");
    assert_eq!(complete.title.as_deref(), Some("Sample Title"));
    assert_eq!(complete.tags, vec![Tag::Complete]);
    assert_eq!(complete.group.as_deref(), Some("Group A"));
    assert_eq!(complete.volume.map(|p| p.range), Some(range(1, 10)));
    let two = parse("Sample Title Digital Complete - c001-050");
    assert_eq!(two.title.as_deref(), Some("Sample Title"));
    assert_eq!(two.tags, vec![Tag::Digital, Tag::Complete]);
    // Only right before a marker, and never the whole title.
    assert_eq!(parse("Complete v01").title.as_deref(), Some("Complete"));
    assert_eq!(parse("Complete v01").tags, Vec::<Tag>::new());
    let bare = parse("Sample Title Complete 05");
    assert_eq!(bare.title.as_deref(), Some("Sample Title Complete"));
    assert_eq!(bare.tags, Vec::<Tag>::new());
    // A number in the title does not end it before the marker.
    let story = parse("Sample Title 2 The Complete Story v03");
    assert_eq!(
        story.title.as_deref(),
        Some("Sample Title 2 The Complete Story")
    );
    assert_eq!(story.tags, Vec::<Tag>::new());
    assert_eq!(story.volume.map(|p| p.range), Some(range(3, 3)));
}

#[test]
fn title_words_set_neither_kind_nor_tags() {
    for name in [
        "The Extra Mile v01",
        "Bonus Round Atlas c05",
        "A Special Courier v02",
    ] {
        let parsed = parse(name);
        assert_eq!(parsed.kind, Kind::Regular, "{name}");
        assert_eq!(parsed.tags, Vec::<Tag>::new(), "{name}");
        assert_eq!(
            parser::manga::parse_name(name).kind,
            Kind::Regular,
            "{name}"
        );
    }
    assert_eq!(
        parse("The Extra Mile v01").title.as_deref(),
        Some("The Extra Mile")
    );
}

#[test]
fn a_trailing_extension_does_not_hide_the_group() {
    let name = parse("Sample Title v01 (Digital) [Group A].cbz");
    assert_eq!(name.group.as_deref(), Some("Group A"));
    assert_eq!(name.title.as_deref(), Some("Sample Title"));
    assert_eq!(name.tags, vec![Tag::Digital]);
    let upper = parse("Sample Title v01 [Group A].EPUB");
    assert_eq!(upper.group.as_deref(), Some("Group A"));
    // An unknown extension is part of the name.
    assert_eq!(parse("Sample Title v01 [Group A].xyz").group, None);
}

#[test]
fn hidden_characters_leave_group_and_title() {
    let name = parse(
        "[Group\u{e0041}\u{e0042} A\u{fe0f}\u{3164}] Sam\u{115f}ple\u{1160} Ti\u{e0100}tle\u{ffa0} v01",
    );
    assert_eq!(name.group.as_deref(), Some("Group A"));
    assert_eq!(name.title.as_deref(), Some("Sample Title"));
    // A group made only of hidden characters is no group.
    let blank = parse("[\u{3164}\u{e0020}] Sample Title v01");
    assert_eq!(blank.group, None);
    assert_eq!(blank.title.as_deref(), Some("Sample Title"));
}

#[test]
fn an_unclosed_bracket_makes_the_name_plain_text() {
    let name = parse("[Group A Sample Title v01 (Digital)");
    assert_eq!(name.group, None);
    // Nothing is in brackets any more, so `Digital` after the number is a
    // tag, and the title keeps the stray bracket's text.
    assert_eq!(name.tags, vec![Tag::Digital]);
    assert_eq!(name.title.as_deref(), Some("[Group A Sample Title"));
    assert_eq!(name.volume.map(|p| p.range), Some(range(1, 1)));
    let stray = parse("Sample Title] v02 [Group B]");
    assert_eq!(stray.group, None);
}

#[test]
fn plural_unit_words() {
    assert_eq!(volumes("Sample Title Vols. 1-5"), Some(range(1, 5)));
    assert_eq!(volumes("Sample Title Volumes 01-10"), Some(range(1, 10)));
    assert_eq!(chapters("Sample Title Chapters 1-20"), Some(range(1, 20)));
    assert_eq!(chapters("Sample Title Chs. 001-040"), Some(range(1, 40)));
    assert_eq!(volumes("Sample Title v01-v12"), Some(range(1, 12)));
    assert_eq!(
        parse("Sample Title Vols. 1-5").title.as_deref(),
        Some("Sample Title")
    );
}

#[test]
fn kinds_at_release_level() {
    assert_eq!(parse("Sample Title v02 Extra").kind, Kind::Extra);
    assert!(parse("Sample Title v02 Extra").has(Tag::Extras));
    // Extras added to volumes, or to a range, do not make it an extra.
    assert_eq!(parse("Sample Title v05 + Extras").kind, Kind::Regular);
    assert!(parse("Sample Title v05 + Extras").has(Tag::Extras));
    assert_eq!(parse("Sample Title v01-10 Extras").kind, Kind::Regular);
    assert_eq!(
        parse("Sample Title v01 Bonus (Complete)").kind,
        Kind::Regular
    );
    // Extras the tag list has no word for still carry the tag.
    let side = parse("Sample Title Side Story c01");
    assert_eq!(side.kind, Kind::Extra);
    assert!(side.has(Tag::Extras));
    assert_eq!(parse("紙の灯籠 番外編").kind, Kind::Extra);
    assert_eq!(parse("Sample Title SP 01").kind, Kind::Special);
}

#[test]
fn a_full_release_name() {
    let name = parse("[Group A] Sample Title - Vol. 01-05 (Digital) (2021) [1.4 GB].cbz");
    assert_eq!(
        name,
        ReleaseName {
            title: Some("Sample Title".to_owned()),
            volume: Some(Parsed {
                range: range(1, 5),
                confidence: Confidence::High,
            }),
            chapter: None,
            unmarked: None,
            kind: Kind::Regular,
            tags: vec![Tag::Digital],
            group: Some("Group A".to_owned()),
            languages: Vec::new(),
        }
    );
}

#[test]
fn invisible_characters_are_dropped() {
    // Bidi overrides, zero-width spaces, controls and a soft hyphen.
    let name = parse("[Group\u{202e} A] Sample\u{200b} Title\u{0007} v01\u{00ad}");
    assert_eq!(name.group.as_deref(), Some("Group A"));
    assert_eq!(name.title.as_deref(), Some("Sample Title"));
    assert_eq!(name.volume.map(|p| p.range), Some(range(1, 1)));
    let nul = parse("Sample\0Title v01\r\n[Group\tA]");
    assert_eq!(nul.title.as_deref(), Some("Sample Title"));
    assert_eq!(nul.group.as_deref(), Some("Group A"));
}

#[test]
fn hostile_input() {
    assert_eq!(parse(""), ReleaseName::default());
    assert_eq!(parse("[]()"), ReleaseName::default());
    assert_eq!(parse("[[[[[[").group, None);
    assert_eq!(parse("]]]]").group, None);
    // Deep nesting is one bracket.
    let deep = format!(
        "{}Group A{} Sample Title v01",
        "[".repeat(400),
        "]".repeat(400)
    );
    let parsed = parse(&deep);
    assert_eq!(parsed.volume.map(|p| p.range), Some(range(1, 1)));
    // Unbalanced brackets are plain text, as in the file-name parser.
    let unclosed = parse("[Group A Sample Title v03");
    assert_eq!(unclosed.group, None);
    assert_eq!(unclosed.volume.map(|p| p.range), Some(range(3, 3)));
    // Numbers too large for a volume are not volumes.
    assert_eq!(parse("Sample Title v99999999999999999999").volume, None);
}

#[test]
fn input_past_the_cap_is_ignored() {
    let padding = "x".repeat(MAX_INPUT);
    // The volume is past the cap.
    assert_eq!(parse(&format!("{padding} v01")).volume, None);
    // A multi-byte char across the cap is not split.
    let mut name = "a".repeat(MAX_INPUT - 1);
    name.push('é');
    assert!(parse(&name).title.is_some_and(|t| t.len() < MAX_INPUT));
}

/// The fastest of `rounds` parses of `name`: the least a loaded machine
/// can add to it is nothing, so the minimum is the parser's own cost.
fn fastest_parse(name: &str, rounds: usize) -> Duration {
    (0..rounds)
        .map(|_| {
            let start = Instant::now();
            let _ = std::hint::black_box(parse(std::hint::black_box(name)));
            start.elapsed()
        })
        .min()
        .unwrap_or_default()
}

/// Hostile names cost about what an ordinary name of the same length
/// does: no shape makes the parser superlinear. Measured against that
/// name on the same machine at the same time, and by the fastest of
/// several runs, so a loaded or slow machine moves both sides alike.
#[test]
fn long_hostile_names_parse_quickly() {
    let shapes = [
        "1.".repeat(MAX_INPUT),
        "v".repeat(MAX_INPUT),
        "v1-".repeat(MAX_INPUT),
        "[(".repeat(MAX_INPUT),
        "第".repeat(MAX_INPUT),
        "十".repeat(MAX_INPUT),
        "+ extras ".repeat(MAX_INPUT),
        "0".repeat(MAX_INPUT),
        format!("1.{}", "9".repeat(MAX_INPUT)),
        "Vols ".repeat(MAX_INPUT),
        "\u{202e}".repeat(MAX_INPUT),
    ];
    let ordinary = "Example Manga ".repeat(MAX_INPUT);
    let rounds = 20;
    for shape in &shapes {
        // Interleaved, so both sides see the same load.
        let baseline = fastest_parse(&ordinary, rounds);
        let hostile = fastest_parse(shape, rounds);
        // The worst shapes cost about 15 times the ordinary name (digit
        // and numeral runs); a quadratic pass over the 1 KiB cap would
        // cost hundreds of times. A millisecond floor covers timer grain.
        let bound = baseline * 40 + Duration::from_millis(1);
        assert!(
            hostile < bound,
            "{hostile:?} against {baseline:?} for an ordinary name"
        );
    }
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn title() -> impl Strategy<Value = String> {
        // Words with no digits, no marker-like starts and no tag words.
        prop::collection::vec("[A-Z][a-z]{3,8}", 1..4)
            .prop_map(|w| w.join(" "))
            .prop_filter("no keywords", |t| {
                t.split(' ').all(|w| {
                    let w = w.to_lowercase();
                    ![
                        "extra", "extras", "bonus", "omake", "special", "specials", "oneshot",
                        "scan", "scans", "color", "colour", "batch", "complete", "omnibus",
                        "digital", "colored", "coloured", "scanned", "chapters", "volumes",
                        // The parser's unit and format words (`release.rs`).
                        "epub", "vols", "volume", "chap", "chapter",
                    ]
                    .contains(&w.as_str())
                })
            })
    }

    fn group() -> impl Strategy<Value = String> {
        "Group [A-Z]{1,3}"
    }

    fn visible(text: &str) -> bool {
        !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
        })
    }

    proptest! {
        #[test]
        fn never_panics(name in "\\PC{0,1500}") {
            let parsed = parse(&name);
            for p in [parsed.volume, parsed.chapter, parsed.unmarked].into_iter().flatten() {
                prop_assert!(p.range.start <= p.range.end);
            }
            prop_assert!(parsed.tags.windows(2).all(|w| w[0] < w[1]));
        }

        #[test]
        fn any_chars_never_panic(name in any::<String>()) {
            let parsed = parse(&name);
            prop_assert!(parsed.title.as_deref().is_none_or(visible));
            prop_assert!(parsed.group.as_deref().is_none_or(visible));
        }

        /// Names made of the characters the parser branches on.
        #[test]
        fn bracket_soup_never_panics(
            name in "[\\[\\](){}【】「」vVcC0-9 .+&\\-~第巻話a-z]{0,200}",
        ) {
            let parsed = parse(&name);
            if let Some(group) = &parsed.group {
                prop_assert!(group.chars().count() <= MAX_GROUP);
                prop_assert!(!group.is_empty());
            }
        }

        #[test]
        fn release_round_trip(
            group in group(),
            title in title(),
            first in 1u32..500,
            len in 1u32..50,
            trailing in any::<bool>(),
        ) {
            let last = first + len;
            let name = if trailing {
                format!("{title} v{first:02}-{last:02} (Digital) [{group}]")
            } else {
                format!("[{group}] {title} v{first:02}-{last:02} (Digital)")
            };
            let parsed = parse(&name);
            prop_assert_eq!(parsed.group, Some(group));
            prop_assert_eq!(parsed.title, Some(title));
            prop_assert_eq!(parsed.volume.map(|p| p.range), Some(range(first, last)));
            prop_assert_eq!(parsed.tags, vec![Tag::Digital]);
            prop_assert_eq!(parsed.kind, Kind::Regular);
        }

        #[test]
        fn one_name_parses_within_a_millisecond_budget(name in "\\PC{0,1024}") {
            let start = Instant::now();
            let _ = parse(&name);
            // Generous for a debug build; the average is far lower.
            prop_assert!(start.elapsed() < Duration::from_millis(20));
        }
    }
}

#[test]
fn languages_come_from_words_and_codes_in_the_name() {
    use Language::{
        Chinese, English, French, German, Italian, Japanese, Korean, Portuguese, Raw, Spanish,
    };
    let cases: &[(&str, &[Language])] = &[
        ("[Group A] Sample Title v01 [English]", &[English]),
        ("Sample Title v01 [EN]", &[English]),
        ("Sample Title v01 (Digital, Eng)", &[English]),
        ("Sample Title v01-05 English", &[English]),
        ("Sample Title v01 [JP]", &[Japanese]),
        ("Sample Title v01 (Japanese)", &[Japanese]),
        ("[Raw] Sample Title v01", &[Raw]),
        ("Sample Title v01 RAW", &[Raw]),
        ("Sample Title v01 [Raw] [JPN]", &[Japanese, Raw]),
        ("Sample Title v01 [ES]", &[Spanish]),
        ("Sample Title v01 (Español)", &[Spanish]),
        ("Sample Title v01 [Spanish]", &[Spanish]),
        ("Sample Title v01 [FR]", &[French]),
        ("Sample Title v01 (Français)", &[French]),
        ("Sample Title v01 [DE]", &[German]),
        ("Sample Title v01 [ITA]", &[Italian]),
        ("Sample Title v01 [PT]", &[Portuguese]),
        ("Sample Title v01 [ZH]", &[Chinese]),
        ("Sample Title v01 [KOR]", &[Korean]),
        ("Sample Title v01 [EN] [ES]", &[English, Spanish]),
        ("Sample Title v01 [EN] (English)", &[English]),
        // Nothing said: nothing known.
        ("[Group A] Sample Title v01 (Digital)", &[]),
        ("Sample Title v01", &[]),
        // Before the number, a language word is the title's.
        ("English Lessons v01", &[]),
        ("The Raw Deal c05", &[]),
        // A code counts only in a bracket of generic words.
        ("Sample Title v01 en", &[]),
        ("Sample Title v01 (Edition de luxe)", &[]),
        ("Sample Title v01 (It Begins)", &[]),
        // The group is opaque: what it says is not read.
        ("[Group EN] Sample Title v01", &[]),
        ("Sample Title v01 [English Group A]", &[]),
    ];
    for (name, want) in cases {
        assert_eq!(parse(name).languages, *want, "{name}");
    }
}

#[test]
fn a_language_bracket_is_not_a_group() {
    let name = parse("Sample Title v01 [English]");
    assert_eq!(name.group, None);
    assert_eq!(name.title.as_deref(), Some("Sample Title"));
    let both = parse("[Group A] Sample Title v01 [EN]");
    assert_eq!(both.group.as_deref(), Some("Group A"));
    assert_eq!(both.languages, [Language::English]);
}
