// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Title search: scripts, case, diacritics, short words and query syntax.

mod common;

use std::path::Path;

use common::{Fixture, at, chapter, library, work};

/// No titles.
const NONE: [&str; 0] = [];

const TITLES: &[&str] = &[
    "Example Series",
    "Another Example",
    "Café Stories",
    "見本の物語",
    "見本の物語 外伝",
    "てすとの日々",
    "100% Placeholder",
    r#"The "Quoted" Tale"#,
];

fn fixture() -> Fixture {
    let f = Fixture::new();
    let works = TITLES
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let dir = format!("work-{i}");
            let file = format!("{dir}/1.cbz");
            work(
                &dir,
                title,
                vec![chapter(&file, Some("1"), &format!("h{i}"))],
            )
        })
        .collect();
    f.store
        .upsert_library(library(Path::new("/library"), works), at(1))
        .unwrap();
    f
}

fn titles(f: &Fixture, query: &str) -> Vec<String> {
    let mut found: Vec<String> = f
        .store
        .search(query, 50)
        .unwrap()
        .into_iter()
        .map(|w| w.title)
        .collect();
    found.sort();
    found
}

#[test]
fn ascii_matches_substrings_in_any_case() {
    let f = fixture();
    assert_eq!(titles(&f, "example"), ["Another Example", "Example Series"]);
    assert_eq!(titles(&f, "XAMPL"), ["Another Example", "Example Series"]);
    assert_eq!(titles(&f, "series"), ["Example Series"]);
    assert_eq!(titles(&f, "nothing like it"), NONE);
}

#[test]
fn every_word_must_match() {
    let f = fixture();
    assert_eq!(titles(&f, "example another"), ["Another Example"]);
    assert_eq!(titles(&f, "example café"), NONE);
}

#[test]
fn diacritics_are_folded() {
    let f = fixture();
    assert_eq!(titles(&f, "cafe"), ["Café Stories"]);
    assert_eq!(titles(&f, "CAFÉ"), ["Café Stories"]);
}

#[test]
fn japanese_matches_substrings_without_spaces() {
    let f = fixture();
    assert_eq!(titles(&f, "見本の物語"), ["見本の物語", "見本の物語 外伝"]);
    // From the middle of a word: no word boundaries are needed.
    assert_eq!(titles(&f, "の物語"), ["見本の物語", "見本の物語 外伝"]);
    assert_eq!(titles(&f, "すとの"), ["てすとの日々"]);
}

#[test]
fn words_shorter_than_three_characters_still_match() {
    let f = fixture();
    assert_eq!(titles(&f, "外伝"), ["見本の物語 外伝"]);
    assert_eq!(titles(&f, "物語 外伝"), ["見本の物語 外伝"]);
    assert_eq!(titles(&f, "日"), ["てすとの日々"]);
    assert_eq!(titles(&f, "ex"), ["Another Example", "Example Series"]);
}

#[test]
fn query_syntax_is_matched_literally() {
    let f = fixture();
    assert_eq!(titles(&f, "100%"), ["100% Placeholder"]);
    assert_eq!(
        titles(&f, "%"),
        ["100% Placeholder"],
        "% matched as a wildcard"
    );
    assert_eq!(titles(&f, "_"), NONE, "_ matched as a wildcard");
    assert_eq!(titles(&f, r#""Quoted""#), [r#"The "Quoted" Tale"#]);
    for syntax in [
        "AND",
        "OR",
        "NOT",
        "*",
        "-",
        "(",
        "title:",
        "NEAR(a b)",
        r#"""#,
    ] {
        // Must not be an FTS5 syntax error.
        f.store.search(syntax, 10).unwrap();
    }
}

#[test]
fn empty_queries_and_limits() {
    let f = fixture();
    assert_eq!(f.store.search("", 10).unwrap(), []);
    assert_eq!(f.store.search("   ", 10).unwrap(), []);
    assert_eq!(f.store.search("example", 0).unwrap(), []);
    assert_eq!(f.store.search("example", 1).unwrap().len(), 1);
    assert_eq!(f.store.search("e", 3).unwrap().len(), 3);
}

#[test]
fn renamed_titles_are_reindexed_and_missing_works_hidden() {
    let f = fixture();
    let mut works: Vec<_> = TITLES
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let dir = format!("work-{i}");
            let file = format!("{dir}/1.cbz");
            work(
                &dir,
                title,
                vec![chapter(&file, Some("1"), &format!("h{i}"))],
            )
        })
        .collect();
    works[0].title = "Renamed Placeholder".into();
    works.remove(1); // "Another Example" is gone from disk.
    f.store
        .upsert_library(library(Path::new("/library"), works), at(2))
        .unwrap();
    assert_eq!(titles(&f, "example"), NONE);
    assert_eq!(titles(&f, "renamed"), ["Renamed Placeholder"]);
}
