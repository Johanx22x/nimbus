// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Manga file-name parsing. Every title here is made up.

// The helpers return Option to compare against parser fields directly.
#![allow(clippy::unnecessary_wraps)]

use parser::manga::{
    Confidence, Kind, MangaName, Number, NumberRange, Parsed, parse_group, parse_name,
};

fn n(whole: u32) -> Number {
    Number::whole(whole)
}

fn frac(whole: u32, thousandths: u16) -> Number {
    Number { whole, thousandths }
}

fn single(number: Number, confidence: Confidence) -> Option<Parsed> {
    Some(Parsed {
        range: NumberRange::single(number),
        confidence,
    })
}

fn range(start: Number, end: Number, confidence: Confidence) -> Option<Parsed> {
    Some(Parsed {
        range: NumberRange { start, end },
        confidence,
    })
}

fn volume(name: &str) -> Option<Parsed> {
    parse_name(name).volume
}

fn chapter(name: &str) -> Option<Parsed> {
    parse_name(name).chapter
}

use Confidence::{High, Low, Medium};

#[test]
fn volume_markers() {
    assert_eq!(volume("Paper Lantern v01.cbz"), single(n(1), High));
    assert_eq!(volume("Paper Lantern Vol. 1.cbz"), single(n(1), High));
    assert_eq!(volume("Paper Lantern Vol.12"), single(n(12), High));
    assert_eq!(volume("Paper Lantern Volume 01.epub"), single(n(1), High));
    assert_eq!(volume("Paper_Lantern_vol_3"), single(n(3), High));
    assert_eq!(volume("Paper Lantern v2"), single(n(2), Medium));
    assert_eq!(volume("PAPER LANTERN V07"), single(n(7), High));
}

#[test]
fn chapter_markers() {
    assert_eq!(chapter("Paper Lantern c001.cbz"), single(n(1), High));
    assert_eq!(
        chapter("Paper Lantern ch. 12.5"),
        single(frac(12, 500), High)
    );
    assert_eq!(chapter("Paper Lantern Chapter 3"), single(n(3), High));
    assert_eq!(chapter("Paper Lantern Ch.045"), single(n(45), High));
    assert_eq!(chapter("Paper Lantern Chap 7"), single(n(7), High));
    assert_eq!(chapter("Paper Lantern #12"), single(n(12), Medium));
    assert_eq!(chapter("Paper Lantern c5"), single(n(5), Medium));
}

#[test]
fn volume_and_chapter_together() {
    let name = parse_name("Paper Lantern v03 c012.cbz");
    assert_eq!(name.volume, single(n(3), High));
    assert_eq!(name.chapter, single(n(12), High));
    assert_eq!(name.title.as_deref(), Some("Paper Lantern"));

    let packed = parse_name("Paper Lantern v01c003");
    assert_eq!(packed.volume, single(n(1), High));
    assert_eq!(packed.chapter, single(n(3), High));

    let words = parse_name("Paper Lantern - Vol. 2 Chapter 10.5 - The Ferry");
    assert_eq!(words.volume, single(n(2), High));
    assert_eq!(words.chapter, single(frac(10, 500), High));
}

#[test]
fn ranges() {
    assert_eq!(chapter("Paper Lantern c001-010"), range(n(1), n(10), High));
    assert_eq!(chapter("Paper Lantern c001-c010"), range(n(1), n(10), High));
    assert_eq!(chapter("Paper Lantern Ch. 1 - 5"), range(n(1), n(5), High));
    assert_eq!(volume("Paper Lantern v01-03"), range(n(1), n(3), High));
    assert_eq!(volume("Paper Lantern Vol. 1~3"), range(n(1), n(3), High));
    // A backwards range is not a range.
    assert_eq!(chapter("Paper Lantern c010-001"), single(n(10), High));
}

#[test]
fn japanese_markers() {
    let tome = parse_name("紙の灯籠 第1巻");
    assert_eq!(tome.volume, single(n(1), High));
    assert_eq!(tome.title.as_deref(), Some("紙の灯籠"));
    assert_eq!(chapter("紙の灯籠 第12話"), single(n(12), High));
    assert_eq!(chapter("紙の灯籠 12話"), single(n(12), High));
    assert_eq!(chapter("紙の灯籠 第3章"), single(n(3), High));
    assert_eq!(volume("紙の灯籠 第十二巻"), single(n(12), High));
    assert_eq!(volume("紙の灯籠 第二〇巻"), single(n(20), High));
    assert_eq!(volume("紙の灯籠 第百五巻"), single(n(105), High));
    assert_eq!(volume("紙の灯籠 第１巻"), single(n(1), High));
    assert_eq!(chapter("紙の灯籠 第1-3話"), range(n(1), n(3), High));
    assert_eq!(chapter("紙の灯籠 第一話"), single(n(1), High));
    assert_eq!(volume("紙の灯籠 十二巻"), single(n(12), Medium));
    let both = parse_name("紙の灯籠 第2巻 第15話");
    assert_eq!(both.volume, single(n(2), High));
    assert_eq!(both.chapter, single(n(15), High));
}

#[test]
fn kanji_in_ordinary_words_are_not_chapters() {
    // もう一回 means "once more": 一回 is not chapter 1.
    let name = parse_name("もう一回 第3巻");
    assert_eq!(name.chapter, None);
    assert_eq!(name.volume, single(n(3), High));
    assert_eq!(name.title.as_deref(), Some("もう一回"));
    assert_eq!(parse_name("三章の灯").chapter, None);
}

#[test]
fn extras_and_specials() {
    assert_eq!(parse_name("Paper Lantern v02 Extra").kind, Kind::Extra);
    assert_eq!(parse_name("Paper Lantern - Omake 01").kind, Kind::Extra);
    assert_eq!(parse_name("Paper Lantern (Bonus)").kind, Kind::Extra);
    assert_eq!(parse_name("Paper Lantern Side Story c01").kind, Kind::Extra);
    assert_eq!(parse_name("Paper Lantern SP 01").kind, Kind::Special);
    assert_eq!(parse_name("Paper Lantern Specials").kind, Kind::Special);
    assert_eq!(parse_name("Paper Lantern Oneshot").kind, Kind::Special);
    assert_eq!(parse_name("紙の灯籠 番外編").kind, Kind::Extra);
    assert_eq!(parse_name("紙の灯籠 特別編").kind, Kind::Special);
    // A keyword as the first word belongs to the title.
    assert_eq!(parse_name("Special Courier v01").kind, Kind::Regular);
    assert_eq!(parse_name("Paper Lantern v01").kind, Kind::Regular);
}

#[test]
fn brackets_are_ignored_for_numbers() {
    let name = parse_name("[Fictional Scans] Paper Lantern v04 (2019) [1080].cbz");
    assert_eq!(name.volume, single(n(4), High));
    assert_eq!(name.chapter, None);
    assert_eq!(name.unmarked, None);
    assert_eq!(name.title.as_deref(), Some("Paper Lantern"));
}

#[test]
fn bare_numbers_are_unmarked() {
    let only = parse_name("Paper Lantern 012.cbz");
    assert_eq!(only.volume, None);
    assert_eq!(only.chapter, None);
    assert_eq!(only.unmarked, single(n(12), Medium));
    assert_eq!(only.title.as_deref(), Some("Paper Lantern"));

    let many = parse_name("Station 9 - 014");
    assert_eq!(many.unmarked, single(n(14), Low));
    assert_eq!(many.title.as_deref(), Some("Station 9"));

    assert_eq!(parse_name("001-010").unmarked, range(n(1), n(10), Medium));
}

#[test]
fn words_that_look_like_markers_are_not() {
    assert_eq!(parse_name("Chorus of Embers").chapter, None);
    assert_eq!(parse_name("Revolver 2").volume, None);
    assert_eq!(parse_name("The Archive v2ray").volume, None);
    assert_eq!(parse_name("Echo 5").chapter, None);
    assert_eq!(parse_name("Echo 5").unmarked, single(n(5), Medium));
}

#[test]
fn folder_names_and_odd_input() {
    assert_eq!(volume("Vol. 1.5"), single(frac(1, 500), High));
    assert_eq!(parse_name(""), MangaName::default());
    assert_eq!(parse_name("..."), MangaName::default());
    let huge = parse_name("c99999999999999999999");
    assert_eq!(huge.chapter, None);
    assert_eq!(
        parse_name("Paper Lantern [unclosed v03").volume,
        single(n(3), High)
    );
}

#[test]
fn display_of_numbers() {
    assert_eq!(n(12).to_string(), "12");
    assert_eq!(frac(12, 500).to_string(), "12.5");
    assert_eq!(frac(3, 25).to_string(), "3.025");
}

#[test]
fn a_group_takes_the_unit_of_its_siblings() {
    let names = [
        "Paper Lantern v01.cbz",
        "Paper Lantern v02.cbz",
        "Paper Lantern 03.cbz",
    ];
    let parsed = parse_group("Paper Lantern", &names);
    assert_eq!(parsed[2].volume, single(n(3), Medium));
    assert_eq!(parsed[2].unmarked, None);
    assert!(
        parsed
            .iter()
            .all(|p| p.title.as_deref() == Some("Paper Lantern"))
    );

    let chapters = ["Paper Lantern c001.cbz", "Paper Lantern 002.cbz"];
    assert_eq!(
        parse_group("Paper Lantern", &chapters)[1].chapter,
        single(n(2), Medium)
    );
}

#[test]
fn a_group_strips_digits_in_the_series_title() {
    let names = [
        "Station 9 - 001.cbz",
        "Station 9 - 002.cbz",
        "Station 9 - 010.cbz",
    ];
    let alone = parse_name(names[0]);
    assert_eq!(alone.unmarked, single(n(1), Low));
    let parsed = parse_group("Station 9", &names);
    let numbers: Vec<_> = parsed.iter().map(|p| p.unmarked).collect();
    assert_eq!(
        numbers,
        [
            single(n(1), Medium),
            single(n(2), Medium),
            single(n(10), Medium)
        ]
    );
    assert_eq!(parsed[0].title.as_deref(), Some("Station 9"));
}

#[test]
fn a_group_without_the_folder_name_uses_the_common_prefix() {
    let names = ["Lantern 7 001.cbz", "Lantern 7 002.cbz"];
    let parsed = parse_group("Some Other Folder", &names);
    assert_eq!(parsed[0].unmarked, single(n(1), Medium));
    assert_eq!(parsed[1].unmarked, single(n(2), Medium));
    assert_eq!(parsed[1].title.as_deref(), Some("Lantern 7"));
}

#[test]
fn a_group_keeps_duplicates_low() {
    let names = ["Station 9 - 001 a.cbz", "Station 9 - 001 b.cbz"];
    let parsed = parse_group("Unrelated", &names);
    assert!(
        parsed
            .iter()
            .all(|p| p.unmarked.unwrap().confidence == Medium)
    );
    let dupes = parse_group("x", &["A 1 2", "B 1 2"]);
    assert!(dupes.iter().all(|p| p.unmarked.unwrap().confidence == Low));
}

#[test]
fn a_group_of_volume_folders_keeps_its_markers() {
    let parsed = parse_group("Paper Lantern", &["Vol. 01", "Vol. 02"]);
    assert_eq!(parsed[0].volume, single(n(1), High));
    assert_eq!(parsed[1].volume, single(n(2), High));
    assert!(
        parsed
            .iter()
            .all(|p| p.unmarked.is_none() && p.title.is_none())
    );

    let chapters = parse_group("Elsewhere", &["Ch. 1 Dawn", "Ch. 2 Dusk"]);
    assert_eq!(chapters[1].chapter, single(n(2), High));
}

#[test]
fn a_group_keeps_extras_and_specials() {
    let names = [
        "Paper Lantern v01.cbz",
        "Paper Lantern Extras.cbz",
        "Paper Lantern Special 01.cbz",
    ];
    let parsed = parse_group("Paper Lantern", &names);
    assert_eq!(parsed[0].kind, Kind::Regular);
    assert_eq!(parsed[1].kind, Kind::Extra);
    assert_eq!(parsed[2].kind, Kind::Special);
    // A series whose title starts with a keyword stays regular.
    let courier = parse_group("Special Courier", &["Special Courier v01.cbz"]);
    assert_eq!(courier[0].kind, Kind::Regular);
}

#[test]
fn a_group_of_folders_with_extras() {
    let names = ["Vol. 01", "Vol. 02", "Extras"];
    let parsed = parse_group("Paper Lantern", &names);
    assert_eq!(parsed[0].volume, single(n(1), High));
    assert_eq!(parsed[2].volume, None);
    // A name that is only a keyword is that kind.
    assert_eq!(parsed[2].kind, Kind::Extra);
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn title() -> impl Strategy<Value = String> {
        // Words with no digits and no marker-like starts.
        prop::collection::vec("[A-Z][a-z]{2,8}", 1..4).prop_map(|w| w.join(" "))
    }

    proptest! {
        #[test]
        fn never_panics(name in "\\PC{0,64}") {
            let _ = parse_name(&name);
            let _ = parse_group(&name, &[name.as_str(), "x 1"]);
        }

        /// Names made of marker characters, where the parser branches most.
        #[test]
        fn marker_soup_never_panics(
            name in "[vVcCh第巻話章#0-9 .~\\-一二十百千〇\\[\\]()０-９_]{0,40}",
            siblings in prop::collection::vec("[vc0-9 .\\-]{0,12}", 0..4),
        ) {
            let parsed = parse_name(&name);
            for p in [parsed.volume, parsed.chapter, parsed.unmarked].into_iter().flatten() {
                prop_assert!(p.range.start <= p.range.end);
            }
            let refs: Vec<&str> = siblings.iter().map(String::as_str).collect();
            prop_assert_eq!(parse_group(&name, &refs).len(), refs.len());
        }

        #[test]
        fn short_markers_round_trip(title in title(), v in 0u32..1000, c in 0u32..10_000) {
            prop_assume!(!title.split(' ').any(|w| {
                let w = w.to_ascii_lowercase();
                ["sp", "extra", "extras", "bonus", "omake", "special", "specials", "oneshot"].contains(&w.as_str())
            }));
            let name = parse_name(&format!("{title} v{v:02} c{c:03}.cbz"));
            prop_assert_eq!(name.volume.map(|p| p.range.start), Some(Number::whole(v)));
            prop_assert_eq!(name.chapter.map(|p| p.range.start), Some(Number::whole(c)));
            prop_assert_eq!(name.title, Some(title));
        }

        #[test]
        fn word_markers_round_trip(title in title(), c in 0u32..10_000, half in any::<bool>()) {
            let written = if half { format!("{c}.5") } else { c.to_string() };
            let name = parse_name(&format!("{title} - Chapter {written}"));
            let expected = Number { whole: c, thousandths: if half { 500 } else { 0 } };
            prop_assert_eq!(name.chapter, Some(Parsed {
                range: NumberRange::single(expected),
                confidence: Confidence::High,
            }));
        }

        #[test]
        fn japanese_round_trip(v in 1u32..10_000, c in 1u32..10_000) {
            let name = parse_name(&format!("灯籠 第{v}巻 第{c}話"));
            prop_assert_eq!(name.volume.map(|p| p.range.start), Some(Number::whole(v)));
            prop_assert_eq!(name.chapter.map(|p| p.range.start), Some(Number::whole(c)));
        }

        #[test]
        fn ranges_are_ordered(name in "[a-z ]{0,6}[vc#]?[0-9]{1,4}[-~][0-9]{1,4}") {
            let parsed = parse_name(&name);
            for p in [parsed.volume, parsed.chapter, parsed.unmarked].into_iter().flatten() {
                prop_assert!(p.range.start <= p.range.end);
            }
        }
    }
}
