// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The names placement gives folders and files, from arbitrary text: a
//! work title, a torrent's file name and a companion's suffix, split at
//! newlines, with the first bytes also read as episode numbers. Every
//! name made is one component the torrent crate's checks accept, within
//! its limit, and cleaning it again changes nothing.

#![no_main]

use app::services::placement::fuzzing::{
    EpisodeNumbers, FONTS, MAX_EPISODE_STEM_BYTES, MAX_FOLDER_BYTES, MAX_LABEL_BYTES,
    MAX_STEM_BYTES, MAX_SUFFIX, SPECIALS, attempt, book_stem, clean, companion, episode, font,
    work_folder,
};
use domain::episode::{EpisodeNumber, EpisodeRange, Season};
use domain::library::Number;
use libfuzzer_sys::fuzz_target;
use parser::anime::{self, Kind};
use torrent::names::{MAX_COMPONENT_BYTES, check_component};

const KINDS: [Kind; 10] = [
    Kind::Regular,
    Kind::Special,
    Kind::Ova,
    Kind::Oad,
    Kind::Ona,
    Kind::Movie,
    Kind::Recap,
    Kind::CreditlessOpening,
    Kind::CreditlessEnding,
    Kind::Preview,
];

fn passes(name: &str, max: usize) {
    assert!(name.len() <= max, "{} bytes", name.len());
    assert!(name.len() <= MAX_COMPONENT_BYTES);
    assert_eq!(check_component(name.as_bytes()), Ok(name), "{name:?}");
}

/// The `n`th little-endian `u32` of `data`, zero past its end.
fn word(data: &[u8], n: usize) -> u32 {
    let mut bytes = [0; 4];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = data.get(n * 4 + i).copied().unwrap_or(0);
    }
    u32::from_le_bytes(bytes)
}

/// Numbers from raw bytes, any value included, and the ones our parser
/// reads in `original`, as placement takes them from a file name.
fn numbers(data: &[u8], original: &str) -> [EpisodeNumbers; 2] {
    let flags = word(data, 0);
    let n = |t| EpisodeNumber::new(Number::from_thousandths(t));
    let (a, b) = (word(data, 2), word(data, 3));
    let raw = EpisodeNumbers {
        kind: KINDS[(flags % 10) as usize],
        season: (flags & 0x100 != 0).then(|| Season::new(word(data, 1))),
        episodes: EpisodeRange::new(n(a.min(b)), n(a.max(b))).filter(|_| flags & 0x200 != 0),
        sure: flags & 0x400 != 0,
    };
    let read = anime::parse(original);
    let (season, episodes) = parser::episodes::file_numbers(&read);
    let parsed = EpisodeNumbers {
        kind: read.kind,
        season,
        episodes,
        sure: flags & 0x800 != 0,
    };
    [raw, parsed]
}

fuzz_target!(|data: &[u8]| {
    let Some((&limit, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    let (title, after) = text.split_once('\n').unwrap_or((text, ""));
    let (original, suffix) = after.split_once('\n').unwrap_or((after, ""));
    for max in [usize::from(limit), MAX_COMPONENT_BYTES] {
        if let Some(name) = clean(title, max) {
            passes(&name, max);
            assert_eq!(clean(&name, max).as_deref(), Some(name.as_str()));
        }
    }
    let Some(work) = work_folder(title) else {
        return;
    };
    passes(&work, MAX_FOLDER_BYTES);
    let stem = book_stem(&work, original);
    passes(&stem, MAX_STEM_BYTES);
    for ext in ["", "cbz", "epub"] {
        for n in [1, 2, MAX_SUFFIX] {
            passes(&attempt(&stem, n, ext), MAX_COMPONENT_BYTES);
        }
    }
    for numbers in numbers(rest, original) {
        let placed = episode(&work, &numbers, original);
        passes(&placed.stem, MAX_EPISODE_STEM_BYTES);
        assert_eq!(
            clean(&placed.stem, MAX_EPISODE_STEM_BYTES),
            Some(placed.stem.clone())
        );
        if let Some(folder) = &placed.folder {
            passes(folder, MAX_COMPONENT_BYTES);
            assert!(
                folder == SPECIALS || folder.starts_with("Season "),
                "{folder:?}"
            );
            passes(&attempt(folder, MAX_SUFFIX, ""), MAX_COMPONENT_BYTES);
        }
        for n in [1, 2, MAX_SUFFIX] {
            let video = attempt(&placed.stem, n, "");
            for ext in ["mkv", "webm", "mp4"] {
                passes(&attempt(&video, n, ext), MAX_COMPONENT_BYTES);
            }
            // A companion keeps its video's stem, then at most a label
            // with its clash suffix, and a language tag.
            let named = companion(&video, suffix, n);
            let extra = named
                .strip_prefix(video.as_str())
                .expect("the video's stem first");
            assert!(extra.is_empty() || extra.starts_with('.'), "{extra:?}");
            assert!(extra.len() <= 2 + MAX_LABEL_BYTES + 7 + 8, "{extra:?}");
            for ext in ["ass", "srt", "vtt", "mka"] {
                passes(&attempt(&named, 1, ext), MAX_COMPONENT_BYTES);
            }
        }
    }
    let font = font(original);
    passes(&font, MAX_STEM_BYTES);
    passes(FONTS, MAX_COMPONENT_BYTES);
    for ext in ["ttf", "otf", "ttc"] {
        passes(&attempt(&font, MAX_SUFFIX, ext), MAX_COMPONENT_BYTES);
    }
});
