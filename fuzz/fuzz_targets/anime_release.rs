// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime release names: every line is parsed, and what comes back is
//! checked for order, bounds and visible text; its audio and subtitle
//! languages are read too. The cap must be a cut: anything past it
//! changes nothing.

#![no_main]

use domain::text::looks_blank;
use libfuzzer_sys::fuzz_target;
use parser::anime::{MAX_GROUP, MAX_INPUT, MAX_UNKNOWN, MAX_UNKNOWN_LEN, parse};
use parser::languages;
use parser::matching::normalise;

fn visible(text: &str) -> bool {
    !text.chars().any(char::is_control) && !looks_blank(text)
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for name in text.split('\n').take(64) {
        let r = parse(name);
        if let Some(p) = r.episodes {
            assert!(p.range.start <= p.range.end, "episode range out of order");
        }
        if let Some(s) = r.season {
            assert!(s.start <= s.end, "season range out of order");
        }
        assert!(r.tags.audio.windows(2).all(|w| w[0] < w[1]));
        assert!(r.tags.subtitles.windows(2).all(|w| w[0] < w[1]));
        assert!(r.tags.unknown.len() <= MAX_UNKNOWN);
        for word in &r.tags.unknown {
            assert!(word.chars().count() <= MAX_UNKNOWN_LEN && visible(word));
        }
        if let Some(group) = &r.group {
            assert!(group.chars().count() <= MAX_GROUP && visible(group));
        }
        if let Some(title) = &r.title {
            assert!(visible(title), "title with hidden text");
            assert!(title.len() <= MAX_INPUT);
            // A fixed point within the matcher's own input cap: `&` reads
            // as `and`, so the normal form can outgrow it.
            let once = normalise(title);
            if once.len() <= MAX_INPUT {
                assert_eq!(normalise(&once), once, "normal form is not a fixed point");
            }
        }
        assert_eq!(parse(name), r, "parsing is not deterministic");
        let said = languages::read(name);
        for list in [&said.audio, &said.subtitles, &said.unsaid] {
            for (i, a) in list.iter().enumerate() {
                assert!(!list[i + 1..].contains(a), "a language listed twice");
            }
        }
        if name.len() > MAX_INPUT {
            let mut end = MAX_INPUT;
            while !name.is_char_boundary(end) {
                end -= 1;
            }
            assert_eq!(parse(&name[..end]), r, "the cap is not a cut");
            assert_eq!(languages::read(&name[..end]), said, "the cap is not a cut");
        }
    }
});
