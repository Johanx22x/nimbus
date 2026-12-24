// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The one list of characters that hide or reorder text, and the
//! single-line cleanup built on it.
//!
//! Every crate that shows or checks untrusted text uses these, so a
//! character added here is handled the same way everywhere: torrent file
//! names refuse it, release and feed text drop it, tracker labels remove
//! it.
//!
//! - [`is_invisible`]: format characters that never show and only hide,
//!   reorder or blank text. Removed wherever they are.
//! - [`is_modifier`]: the zero-width joiner and the variation selectors,
//!   which change the character before them. Harmless after a visible
//!   character, hiding with nothing before them.
//! - [`is_hidden`]: either of those, a control character, or a line or
//!   paragraph separator. What a name that must not hide anything (a
//!   file name, a stored title) refuses.

/// Invisible characters that could hide or reorder text, or make a name
/// look blank, removed wherever they are:
///
/// - the bidirectional marks, embeddings, overrides and isolates, and the
///   deprecated format characters U+206A to U+206F;
/// - zero-width spaces and the zero-width non-joiner, word joiners,
///   invisible operators and the byte order mark;
/// - the soft hyphen, the combining grapheme joiner and the Mongolian
///   vowel separator;
/// - the Hangul fillers and the Khmer inherent vowels, which render as
///   nothing and are used for blank names;
/// - the shorthand format controls and the musical symbol beam and slur
///   controls;
/// - the interlinear annotation characters, the tag characters, and the
///   default-ignorable code points reserved around the tags and the
///   variation selectors (U+E0080 to U+E00FF, U+E01F0 to U+E0FFF), which
///   later versions of Unicode may fill with more invisible characters.
///
/// Control characters are not here (see [`is_hidden`]), nor are the
/// joiner and the variation selectors ([`is_modifier`]).
#[must_use]
pub fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}'
            | '\u{e0080}'..='\u{e00ff}'
            | '\u{e01f0}'..='\u{e0fff}'
    )
}

/// Characters that change the one before them: the zero-width joiner,
/// which joins emoji sequences, and the variation selectors (VS1 to
/// VS256 and the Mongolian free variation selectors), which pick an emoji,
/// a standardized variant or an ideographic variant. After a visible
/// character they are harmless; with nothing visible before them they
/// would only hide.
#[must_use]
pub fn is_modifier(c: char) -> bool {
    matches!(
        c,
        '\u{180b}'..='\u{180d}'
            | '\u{180f}'
            | '\u{200d}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}

/// Whether `c` shows nothing of its own or breaks a line: a control
/// character (C0, DEL, C1), an [`is_invisible`] or [`is_modifier`]
/// character, or the line and paragraph separators U+2028 and U+2029.
///
/// Text that must not hide anything (a file name, a stored name)
/// refuses these.
#[must_use]
pub fn is_hidden(c: char) -> bool {
    c.is_control() || is_invisible(c) || is_modifier(c) || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Whether `s` shows nothing: empty, or only whitespace, control,
/// invisible and modifier characters, or the blank Braille pattern
/// (U+2800), which is kept in text but is no name.
#[must_use]
pub fn looks_blank(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace() || c.is_control() || is_invisible(c) || is_modifier(c) || c == '\u{2800}'
    })
}

/// `s` made safe to show on one line, appended to `out`: invisible
/// characters removed, modifiers kept only right after a visible
/// character, control characters and whitespace runs turned into one
/// space, and the ends trimmed.
pub fn push_single_line(s: &str, out: &mut String) {
    let mut space = false;
    // Whether the last character kept is one a modifier can follow.
    let mut base = false;
    let start = out.len();
    for c in s.chars() {
        if is_invisible(c) {
            continue;
        }
        if is_modifier(c) {
            if base && !space {
                out.push(c);
            }
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            space = true;
            base = false;
        } else {
            if space && out.len() > start {
                out.push(' ');
            }
            space = false;
            base = true;
            out.push(c);
        }
    }
}

/// `s` made safe to show on one line, as [`push_single_line`] says.
#[must_use]
pub fn single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_single_line(s, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_is_the_union() {
        for c in [
            '\0',
            '\u{1b}',
            '\u{7f}',
            '\u{85}',
            '\u{202e}',
            '\u{200b}',
            '\u{3164}',
            '\u{115f}',
            '\u{1160}',
            '\u{ffa0}',
            '\u{e0041}',
            '\u{e007f}',
            '\u{fe0f}',
            '\u{e0100}',
            '\u{200d}',
            '\u{2028}',
            '\u{2029}',
            '\u{feff}',
        ] {
            assert!(is_hidden(c), "{c:?}");
        }
        for c in [
            'a', ' ', '紙', '\u{2800}', '\u{2065}', '\u{2070}', '\u{3165}',
        ] {
            assert!(!is_hidden(c), "{c:?}");
        }
    }

    #[test]
    fn single_line_cleans() {
        assert_eq!(
            single_line(" \u{202e}Fic\u{200f}tion\n 2\u{0}\t"),
            "Fiction 2"
        );
        assert_eq!(single_line("a\u{1b}[31mb"), "a [31mb");
        assert_eq!(single_line("x\u{200d}y"), "x\u{200d}y");
        assert_eq!(single_line("\u{fe0f}a \u{fe0f}b"), "a b");
        assert_eq!(single_line("\u{3164}\u{3164}"), "");
        let mut out = String::from("kept ");
        push_single_line("  more ", &mut out);
        assert_eq!(out, "kept more");
    }

    #[test]
    fn blank_names() {
        assert!(looks_blank("\u{3164} \u{2800}\u{200d}"));
        assert!(!looks_blank("a"));
    }
}
