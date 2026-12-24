// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Matching releases to a work: the first line holds the work's titles
//! separated by tabs (romaji, English, native, then synonyms), the second
//! the volumes the library has as bytes, and every further line is one
//! release name, parsed, scored, grouped and compared with the library.
//! Each line is also parsed as an anime name and scored against the same
//! titles as an anime work.

#![no_main]

use std::collections::BTreeSet;

use domain::library::MediaKind;
use libfuzzer_sys::fuzz_target;
use parser::manga::Number;
use parser::matching::{Holdings, Ownership, Strength, Titles, Work, group_by_coverage};
use parser::release::parse;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let mut lines = text.split('\n');
    let titles: Vec<&str> = lines.next().unwrap_or_default().split('\t').collect();
    let synonyms: Vec<String> = titles.iter().skip(3).map(|s| (*s).to_owned()).collect();
    let work = Work::new(
        MediaKind::Manga,
        Titles {
            romaji: titles.first().copied(),
            english: titles.get(1).copied(),
            native: titles.get(2).copied(),
            synonyms: &synonyms,
        },
    );
    let anime = Work::new(
        MediaKind::Anime,
        Titles {
            romaji: titles.first().copied(),
            english: titles.get(1).copied(),
            native: titles.get(2).copied(),
            synonyms: &synonyms,
        },
    );
    let volumes: BTreeSet<Number> = lines
        .next()
        .unwrap_or_default()
        .bytes()
        .map(|b| Number::whole(u32::from(b)))
        .collect();
    let holdings = Holdings {
        chapters: volumes.clone(),
        volumes,
    };

    let names: Vec<&str> = lines.take(64).collect();
    for name in &names {
        let m = anime.score_anime(&parser::anime::parse(name));
        assert!((0.0..=1.0).contains(&m.score), "anime score out of range");
        assert_eq!(m.strength, Strength::of(m.score));
        // A fixed point within the matcher's input cap (`&` grows).
        let once = parser::matching::romanise(name);
        if once.len() <= parser::release::MAX_INPUT {
            assert_eq!(
                parser::matching::romanise(&once),
                once,
                "respelling is not a fixed point"
            );
        }
    }
    let matches: Vec<_> = names.iter().map(|name| work.score(&parse(name))).collect();
    for m in &matches {
        assert!((0.0..=1.0).contains(&m.score), "score out of range");
        assert_eq!(m.strength, Strength::of(m.score));
        let c = holdings.compare(&m.coverage);
        assert!(c.owned.len() as u64 <= c.total);
        assert_eq!(c.ownership == Ownership::Unknown, c.total == 0);
        assert!(c.owned.windows(2).all(|w| w[0] < w[1]));
    }
    let groups = group_by_coverage(&matches);
    let mut seen: Vec<usize> = groups
        .iter()
        .flat_map(|g| g.items.iter().copied())
        .collect();
    seen.sort_unstable();
    seen.dedup();
    let shown = matches
        .iter()
        .filter(|m| m.strength != Strength::Dropped)
        .count();
    assert_eq!(seen.len(), shown, "every shown match is in one group");
});
