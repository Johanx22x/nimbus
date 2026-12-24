// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cleaning text that came from mpv, or that goes to it to be shown.

use domain::text::{looks_blank, single_line};

/// `s` made safe to show on one line and cut to at most `max` bytes on
/// a character boundary; `None` when nothing visible is left.
pub(crate) fn clean(s: &str, max: usize) -> Option<String> {
    let mut out = single_line(s);
    if out.len() > max {
        let cut = out.floor_char_boundary(max);
        out.truncate(cut);
        let kept = out.trim_end().len();
        out.truncate(kept);
    }
    (!looks_blank(&out)).then_some(out)
}

/// Text from mpv or from media (titles, languages, tags, error text)
/// as `Debug` shows it: its length, never its content. Torrent media
/// names whatever it likes there, and `Debug` output ends up in logs.
pub(crate) struct Hidden<'a>(pub(crate) &'a str);

impl std::fmt::Debug for Hidden<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

/// [`Hidden`] for an optional text.
pub(crate) fn hidden(text: Option<&String>) -> Option<Hidden<'_>> {
    text.map(|t| Hidden(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_and_cuts_on_a_boundary() {
        assert_eq!(
            clean("  Example\n\tTitle \u{200b}", 64).as_deref(),
            Some("Example Title")
        );
        assert_eq!(clean("ééé", 5).as_deref(), Some("éé"));
        assert_eq!(clean("ab cd", 3).as_deref(), Some("ab"));
        assert_eq!(clean("\u{202e}\u{200b} \n", 64), None);
        assert_eq!(clean("", 64), None);
    }
}
