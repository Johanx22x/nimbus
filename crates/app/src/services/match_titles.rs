// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The titles a release is matched against (ADR 0021): a work's romaji,
//! English and native titles and its synonyms, cleaned, bounded and
//! without repeats. Pure: no I/O, no GPUI.
//!
//! The tracker adapter already cleans and cuts what it reads, but a
//! [`Media`] may also come from the catalogue cache or the lists kept on
//! disk, decoded without the adapter: so each title is made single-line
//! again with the shared [`domain::text`] list, cut, and compared in the
//! auto-link normal form (`services::sync::normalise`).

use tracker::Media;

use super::sync::normalise;

/// Most synonyms kept for matching, after repeats are left out.
pub const MAX_MATCH_SYNONYMS: usize = 16;

/// Longest title kept for matching, in characters; the rest is cut.
pub const MAX_MATCH_TITLE_CHARS: usize = 256;

/// A work's titles for matching releases to it.
///
/// Each title is single-line, free of hidden and reordering characters,
/// at most [`MAX_MATCH_TITLE_CHARS`] long, and has at least one letter or
/// digit. No two of them are equal after the auto-link normalisation: a title equal to
/// an earlier one (romaji, then English, then native, then the synonyms
/// in the tracker's order) is left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchTitles {
    /// The romanised title.
    pub romaji: Option<String>,
    /// The English title, unless it reads as the romaji one.
    pub english: Option<String>,
    /// The title in its original script, unless it reads as one before.
    pub native: Option<String>,
    /// Other names the tracker lists, at most [`MAX_MATCH_SYNONYMS`].
    pub synonyms: Vec<String>,
}

impl MatchTitles {
    /// The titles of `media`.
    #[must_use]
    pub fn of(media: &Media) -> Self {
        let mut seen: Vec<String> = Vec::new();
        let mut keep = |raw: &str| -> Option<String> {
            let title = bounded(raw);
            let key = normalise(&title);
            if key.is_empty() || seen.contains(&key) {
                return None;
            }
            seen.push(key);
            Some(title)
        };
        let t = &media.title;
        let romaji = t.romaji.as_deref().and_then(&mut keep);
        let english = t.english.as_deref().and_then(&mut keep);
        let native = t.native.as_deref().and_then(&mut keep);
        let synonyms = media
            .synonyms
            .iter()
            .filter_map(|s| keep(s))
            .take(MAX_MATCH_SYNONYMS)
            .collect();
        Self {
            romaji,
            english,
            native,
            synonyms,
        }
    }

    /// The one title of a work only on disk, as the scanner named it,
    /// cleaned and cut as [`MatchTitles::of`] does. Empty when it has no
    /// letter or digit.
    #[must_use]
    pub fn local(title: &str) -> Self {
        let title = bounded(title);
        Self {
            romaji: (!normalise(&title).is_empty()).then_some(title),
            ..Self::default()
        }
    }

    /// The first title: what a search for the work types by default.
    #[must_use]
    pub fn main(&self) -> Option<&str> {
        self.iter().next()
    }

    /// Every title, in the order of [`MatchTitles::of`].
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        [&self.romaji, &self.english, &self.native]
            .into_iter()
            .flatten()
            .chain(&self.synonyms)
            .map(String::as_str)
    }

    /// Whether there is no title to match against.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
}

/// `raw` made single-line with [`domain::text::single_line`] and cut to
/// [`MAX_MATCH_TITLE_CHARS`].
fn bounded(raw: &str) -> String {
    let mut out = domain::text::single_line(raw);
    if let Some((at, _)) = out.char_indices().nth(MAX_MATCH_TITLE_CHARS) {
        out.truncate(at);
        out.truncate(out.trim_end().len());
    }
    out
}

#[cfg(test)]
mod tests {
    use tracker::{MediaKind, RemoteId, Title};

    use super::*;

    fn media(romaji: Option<&str>, english: Option<&str>, synonyms: &[&str]) -> Media {
        Media {
            id: RemoteId(1),
            kind: MediaKind::Manga,
            title: Title {
                romaji: romaji.map(str::to_owned),
                english: english.map(str::to_owned),
                native: Some("架空の本".to_owned()),
            },
            synonyms: synonyms.iter().map(|s| (*s).to_owned()).collect(),
            episodes: None,
            chapters: Some(40),
            volumes: None,
            start_year: Some(2031),
            is_adult: Some(false),
        }
    }

    #[test]
    fn titles_and_synonyms_come_in_order() {
        let m = media(
            Some("Kakuu no Hon"),
            Some("Example Manga"),
            &["The Example Book", "Example Tales"],
        );
        let t = MatchTitles::of(&m);
        assert_eq!(
            t.iter().collect::<Vec<_>>(),
            [
                "Kakuu no Hon",
                "Example Manga",
                "架空の本",
                "The Example Book",
                "Example Tales"
            ]
        );
        assert!(!t.is_empty());
    }

    #[test]
    fn repeats_after_normalisation_are_left_out() {
        let m = media(
            Some("Example Manga"),
            Some("EXAMPLE  manga!"),
            &[
                "example-manga",
                "Example Tales",
                "example tales",
                "架空の本",
            ],
        );
        let t = MatchTitles::of(&m);
        assert_eq!(t.english, None, "reads as the romaji title");
        assert_eq!(t.synonyms, ["Example Tales"]);
    }

    #[test]
    fn hidden_characters_go_and_blank_titles_are_dropped() {
        let m = media(
            Some("Exa\u{200b}mple\u{202e} Manga\n"),
            Some("\u{2066}\u{feff}"),
            &["\u{3164}", "--- !!", "Side\u{200f}\tStory"],
        );
        let t = MatchTitles::of(&m);
        assert_eq!(t.romaji.as_deref(), Some("Example Manga"));
        assert_eq!(t.english, None);
        assert_eq!(t.synonyms, ["Side Story"]);
        for title in t.iter() {
            assert!(!title.chars().any(domain::text::is_hidden), "{title:?}");
        }
    }

    #[test]
    fn synonyms_and_lengths_are_bounded() {
        let names: Vec<String> = (0..40).map(|i| format!("Example Name {i}")).collect();
        let long = "é".repeat(1000);
        let mut m = media(Some(&long), None, &[]);
        // Repeats do not use up the budget: the first sixteen distinct
        // names are kept.
        m.synonyms = std::iter::repeat_n("Example Name 0".to_owned(), 5)
            .chain(names)
            .collect();
        let t = MatchTitles::of(&m);
        assert_eq!(t.romaji.unwrap().chars().count(), MAX_MATCH_TITLE_CHARS);
        assert_eq!(t.synonyms.len(), MAX_MATCH_SYNONYMS);
        assert_eq!(t.synonyms[0], "Example Name 0");
        assert_eq!(t.synonyms[15], "Example Name 15");
    }

    #[test]
    fn a_cut_leaves_no_trailing_space() {
        let title = format!("{} tail", "a".repeat(MAX_MATCH_TITLE_CHARS - 1));
        let t = MatchTitles::of(&media(Some(&title), None, &[]));
        assert_eq!(t.romaji.unwrap(), "a".repeat(MAX_MATCH_TITLE_CHARS - 1));
    }

    #[test]
    fn a_work_with_no_usable_title_has_none() {
        let mut m = media(None, Some("\u{200b}"), &["..."]);
        m.title.native = None;
        assert!(MatchTitles::of(&m).is_empty());
    }
}
