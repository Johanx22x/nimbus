// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Turns the small HTML a tracker puts in its text fields into plain text.
//!
//! The output is shown as text, never rendered, so the goal is readable
//! text with no markup left: line and paragraph breaks are kept, every
//! other tag is dropped with its attributes, `script` and `style` are
//! dropped with their content, and character references are decoded.

/// Longest name of a named character reference that is decoded.
const MAX_ENTITY: usize = 10;

/// Longest input converted, in bytes; the rest is cut at a character
/// boundary. Synopses are a few KiB; this bounds the work on hostile input.
pub const MAX_INPUT: usize = 64 * 1024;

/// `html` as plain text.
///
/// - `<br>` is a line break; `<p>`, `</p>`, `<div>` and `</div>` start a
///   paragraph. Line breaks in the source are spaces, as in HTML.
/// - Other tags are removed. A `<` that does not start a tag is text.
/// - `&amp;`, `&#38;` and `&#x26;` style references are decoded; unknown
///   ones are kept as written.
/// - Control characters become spaces; invisible and bidirectional
///   format characters are removed ([`is_invisible`]); runs of spaces
///   become one; each line is trimmed, and there are at most two line
///   breaks in a row.
/// - Only the first [`MAX_INPUT`] bytes are read.
///
/// The work is linear in the input: every search for the end of a tag,
/// comment or reference either succeeds and consumes what it scanned, or
/// is skipped because the end is known not to exist.
#[must_use]
pub fn plain_text(html: &str) -> String {
    let mut cut = html.len().min(MAX_INPUT);
    while !html.is_char_boundary(cut) {
        cut -= 1;
    }
    convert(&html[..cut])
}

/// [`plain_text`] without the input cap.
fn convert(html: &str) -> String {
    scanned(2 * html.len());
    let ends = Ends {
        tag: html.rfind('>'),
        comment: html.rfind("-->"),
    };
    let mut raw = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(c) = rest.chars().next() {
        let at = html.len() - rest.len();
        if c == '<'
            && let Some(tag) = Tag::read(rest, at, ends)
        {
            rest = &rest[tag.len..];
            match tag.name.as_str() {
                "br" => raw.push('\n'),
                "p" | "div" => raw.push_str("\n\n"),
                "script" | "style" if !tag.closing => {
                    let at = html.len() - rest.len();
                    rest = skip_to_close(rest, at, ends, &tag.name);
                }
                _ => {}
            }
            continue;
        }
        if c == '&'
            && let Some((decoded, len)) = entity(rest)
        {
            raw.push(decoded);
            rest = &rest[len..];
            continue;
        }
        // A line break in the source is only whitespace, as in HTML.
        raw.push(if c == '\n' { ' ' } else { c });
        rest = &rest[c.len_utf8()..];
    }
    tidy(&raw)
}

/// Where the last `>` and the last `-->` of the whole input start: no tag
/// or comment can end after them, so a search past them is never made.
#[derive(Clone, Copy)]
struct Ends {
    tag: Option<usize>,
    comment: Option<usize>,
}

struct Tag {
    /// Lower case; empty for comments and declarations.
    name: String,
    closing: bool,
    /// Bytes from `<` to `>` inclusive.
    len: usize,
}

impl Tag {
    /// The tag at the start of `s`, which begins at byte `at` of the
    /// input, or `None` when the `<` is text.
    fn read(s: &str, at: usize, ends: Ends) -> Option<Self> {
        let after = &s[1..];
        if let Some(comment) = after.strip_prefix("!--") {
            // The comment's text starts at `at + 4`.
            if ends.comment.is_none_or(|e| e < at + 4) {
                return None;
            }
            let end = find_str(comment, "-->")?;
            return Some(Self {
                name: String::new(),
                closing: false,
                len: 4 + end + 3,
            });
        }
        let (closing, body) = match after.strip_prefix('/') {
            Some(b) => (true, b),
            None => (false, after),
        };
        let first = body.chars().next()?;
        if !(first.is_ascii_alphabetic() || (first == '!' && !closing)) {
            return None;
        }
        if ends.tag.is_none_or(|e| e <= at) {
            return None;
        }
        let end = find_str(after, ">")?;
        let name = body
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        Some(Self {
            name,
            closing,
            len: 1 + end + 1,
        })
    }
}

/// `s`, which begins at byte `offset` of the input, after the closing tag
/// of `name`; empty when there is none.
///
/// Only a `</name` followed by a character that ends a name is read as a
/// tag, so the search for its `>` runs only for the real closing tag.
fn skip_to_close<'a>(s: &'a str, offset: usize, ends: Ends, name: &str) -> &'a str {
    let mut at = 0;
    while let Some(i) = find_str(&s[at..], "</") {
        let start = at + i;
        let after = &s[start + 2..];
        let named = after
            .get(..name.len())
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && !after[name.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if named {
            return match Tag::read(&s[start..], offset + start, ends) {
                Some(tag) => &s[start + tag.len..],
                None => "",
            };
        }
        at = start + 2;
    }
    ""
}

/// `hay.find(pat)`, with the bytes it looked at counted in tests.
fn find_str(hay: &str, pat: &str) -> Option<usize> {
    let found = hay.find(pat);
    scanned(found.map_or(hay.len(), |i| i + pat.len()));
    found
}

#[cfg(test)]
thread_local! {
    /// Bytes looked at by every search on this thread, for the test that
    /// the work stays linear.
    static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn scanned(n: usize) {
    SCANNED.with(|c| c.set(c.get() + n));
}

#[cfg(not(test))]
fn scanned(_: usize) {}

/// The character reference at the start of `s` and its length in bytes.
fn entity(s: &str) -> Option<(char, usize)> {
    // Looked for only as far as the longest reference reaches.
    let window = &s.as_bytes()[1..s.len().min(MAX_ENTITY + 3)];
    scanned(window.len());
    let semi = window.iter().position(|b| *b == b';')? + 1;
    let body = &s[1..semi];
    let c = if let Some(num) = body.strip_prefix('#') {
        // Digits only: the integer parsers would also take a sign.
        let n = match num.strip_prefix(['x', 'X']) {
            Some(hex) if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                u32::from_str_radix(hex, 16).ok()?
            }
            None if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) => {
                num.parse().ok()?
            }
            _ => return None,
        };
        char::from_u32(n)?
    } else {
        named(body)?
    };
    Some((c, semi + 1))
}

fn named(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "lsquo" => '\u{2018}',
        "rsquo" => '\u{2019}',
        "ldquo" => '\u{201c}',
        "rdquo" => '\u{201d}',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "middot" => '\u{b7}',
        "times" => '\u{d7}',
        "deg" => '\u{b0}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        "trade" => '\u{2122}',
        _ => return None,
    })
}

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
/// The joiner and the variation selectors are not here: they are removed
/// only when nothing visible comes before them ([`is_modifier`]).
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
/// character they are kept; with nothing visible before them they would
/// only hide, and are removed.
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

/// Whether `s` shows nothing: empty, or only whitespace, control,
/// invisible and modifier characters, or the blank Braille pattern
/// (U+2800), which is kept in text but is no name.
#[must_use]
pub fn looks_blank(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace() || c.is_control() || is_invisible(c) || is_modifier(c) || c == '\u{2800}'
    })
}

/// One line of `s`, cleaned into `out`: invisible characters removed,
/// modifiers kept only after a visible character, control characters and
/// whitespace runs turned into one space, and the ends trimmed.
fn clean_line(s: &str, out: &mut String) {
    let mut space = false;
    // Whether the last character kept is one a modifier can follow.
    let mut base = false;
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
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            base = true;
            out.push(c);
        }
    }
}

/// Longest title or synonym kept, in characters; the rest is cut.
pub const MAX_TITLE_CHARS: usize = 512;
/// Longest genre name kept, in characters; the rest is cut.
pub const MAX_GENRE_CHARS: usize = 64;
/// Most genres, or synonyms, kept for one work.
pub const MAX_LABELS: usize = 32;
/// Longest account name kept, in characters; the rest is cut.
pub const MAX_NAME_CHARS: usize = 64;

/// A custom list name as it is shown: [`label`] at
/// [`MAX_LIST_NAME`](crate::MAX_LIST_NAME).
///
/// Only for display. A list's name is also how the tracker finds it, so
/// the name as read is what writes send back; changing it here would
/// rename the list on the next write.
#[must_use]
pub fn list_label(name: &str) -> String {
    label(name, crate::MAX_LIST_NAME)
}

/// [`single_line`], cut to at most `max` characters.
#[must_use]
pub fn label(s: &str, max: usize) -> String {
    let mut out = single_line(s);
    if let Some((at, _)) = out.char_indices().nth(max) {
        out.truncate(at);
        out.truncate(out.trim_end().len());
    }
    out
}

/// A short label from the tracker (a title or a genre) made safe to show
/// on one line: invisible characters removed, control characters and
/// whitespace runs turned into one space, and the ends trimmed.
#[must_use]
pub fn single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    clean_line(s, &mut out);
    out
}

/// Whitespace and control characters made tidy, as [`plain_text`] says.
fn tidy(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let mut out = String::with_capacity(line.len());
        clean_line(line, &mut out);
        lines.push(out);
    }
    let mut text = String::with_capacity(raw.len());
    let mut blanks = 0;
    for line in lines {
        if line.is_empty() {
            blanks += 1;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blanks > 0 { "\n\n" } else { "\n" });
        }
        blanks = 0;
        text.push_str(&line);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_INPUT, is_invisible, is_modifier, label, list_label, looks_blank, plain_text,
        single_line,
    };

    #[test]
    fn breaks_are_kept_and_tags_dropped() {
        assert_eq!(
            plain_text("A <i>fictional</i> tale.<br>\n<br>\n(Source: <b>nobody</b>)"),
            "A fictional tale.\n\n(Source: nobody)"
        );
        assert_eq!(plain_text("one<br/>two<BR >three"), "one\ntwo\nthree");
        assert_eq!(plain_text("<p>first</p><p>second</p>"), "first\n\nsecond");
        assert_eq!(
            plain_text("see <a href=\"https://example.test/x\" onclick=\"x()\">here</a>."),
            "see here."
        );
    }

    #[test]
    fn source_newlines_and_spaces_collapse() {
        assert_eq!(plain_text("  a\n b \t c  "), "a b c");
        assert_eq!(plain_text("a<br><br><br><br>b"), "a\n\nb");
        assert_eq!(plain_text("<br>a<br>"), "a");
    }

    #[test]
    fn scripts_styles_and_comments_go_with_their_content() {
        assert_eq!(
            plain_text("a<script>alert('<b>x</b>')</script>b<style>p{}</style>c<!-- note -->d"),
            "abcd"
        );
        assert_eq!(plain_text("a<script>never closed"), "a");
    }

    #[test]
    fn references_are_decoded() {
        assert_eq!(
            plain_text("&ldquo;Tom &amp; Jerry&rdquo; &lt;b&gt; &#38; &#x26; &#X41;&nbsp;z"),
            "\u{201c}Tom & Jerry\u{201d} <b> & & A z"
        );
        // Decoded markup stays text and is not parsed again.
        assert_eq!(plain_text("&lt;br&gt;x"), "<br>x");
        // Unknown, malformed or unterminated references are kept.
        assert_eq!(
            plain_text("&bogus; &#xzz; &#12a; & alone &amp"),
            "&bogus; &#xzz; &#12a; & alone &amp"
        );
        assert_eq!(plain_text("&#+38; &#x+26; &#;"), "&#+38; &#x+26; &#;");
        assert_eq!(plain_text("&#1114112;"), "&#1114112;");
    }

    #[test]
    fn references_are_read_up_to_the_longest_name() {
        // A body of `MAX_ENTITY + 1` bytes, `#` included, is the longest
        // read; one byte more and the reference is kept as written.
        assert_eq!(plain_text("&#0000000065;"), "A");
        assert_eq!(plain_text("&#x00000041;x"), "Ax");
        assert_eq!(plain_text("&#00000000065;"), "&#00000000065;");
    }

    #[test]
    fn a_lone_angle_bracket_is_text() {
        assert_eq!(plain_text("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
        assert_eq!(plain_text("x <3 y"), "x <3 y");
        assert_eq!(plain_text("unclosed <b tag"), "unclosed <b tag");
    }

    #[test]
    fn invisible_and_bidi_characters_are_removed() {
        assert_eq!(
            plain_text("a\u{202e}b\u{2066}c\u{2069}\u{200b}d\u{feff}e\u{e0041}f\u{061c}g"),
            "abcdefg"
        );
        assert_eq!(plain_text("a&#x202E;b&#8207;c&#xFEFF;d"), "abcd");
        // The emoji joiner stays.
        assert_eq!(plain_text("x\u{200d}y"), "x\u{200d}y");
        assert_eq!(
            single_line(" \u{202e}Fic\u{200f}tion\n 2\u{0}\t"),
            "Fiction 2"
        );
        assert_eq!(single_line("x\u{200d}y"), "x\u{200d}y");
        for c in ['\u{200c}', '\u{2060}', '\u{2064}', '\u{e007f}', '\u{202a}'] {
            assert!(is_invisible(c), "{c:?}");
        }
        for c in ['\u{200d}', 'a', '\u{2065}', '\u{2070}'] {
            assert!(!is_invisible(c), "{c:?}");
        }
    }

    #[test]
    fn fillers_and_format_controls_are_removed() {
        for c in [
            '\u{00ad}',
            '\u{034f}',
            '\u{115f}',
            '\u{1160}',
            '\u{17b4}',
            '\u{17b5}',
            '\u{180e}',
            '\u{206a}',
            '\u{206f}',
            '\u{3164}',
            '\u{ffa0}',
            '\u{fff9}',
            '\u{fffa}',
            '\u{fffb}',
            '\u{1bca0}',
            '\u{1bca3}',
            '\u{1d173}',
            '\u{1d17a}',
            '\u{e0080}',
            '\u{e00ff}',
            '\u{e01f0}',
            '\u{e0200}',
            '\u{e0fff}',
        ] {
            assert!(is_invisible(c), "{c:?}");
            assert_eq!(single_line(&format!("a{c}b")), "ab", "{c:?}");
            assert_eq!(plain_text(&format!("a{c}b")), "ab", "{c:?}");
        }
        // A name made only of Hangul fillers is blank.
        assert_eq!(label("\u{3164}\u{3164} \u{115f}", 16), "");
        // Their neighbours are kept.
        for c in [
            '\u{00ac}',
            '\u{00ae}',
            '\u{034e}',
            '\u{1161}',
            '\u{17b6}',
            '\u{2070}',
            '\u{3165}',
            '\u{fff8}',
            '\u{fffc}',
            '\u{1bca4}',
            '\u{1d17b}',
            '\u{2800}',
            '\u{e1000}',
        ] {
            assert!(!is_invisible(c), "{c:?}");
        }
    }

    #[test]
    fn selectors_and_joiners_are_kept_only_after_something_visible() {
        // VS16 makes these emoji, VS15 asks for text, VS1 picks a
        // standardized variant, VS17 an ideographic variant (葛󠄀), and the
        // Mongolian selectors a letter form: all kept after their base, and
        // so is the joiner in a joined sequence.
        for s in [
            "\u{2764}\u{fe0f}",
            "\u{263a}\u{fe0f}",
            "\u{2764}\u{fe0e}",
            "1\u{fe0f}\u{20e3}",
            "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
            "\u{2229}\u{fe00}",
            "\u{845b}\u{e0100}",
            "\u{1820}\u{180b}\u{180f}",
        ] {
            assert_eq!(single_line(s), s, "{s:?}");
            assert_eq!(plain_text(s), s, "{s:?}");
        }
        // With nothing visible before them they only hide: removed.
        for c in [
            '\u{200d}',
            '\u{fe00}',
            '\u{fe0f}',
            '\u{180b}',
            '\u{180f}',
            '\u{e0100}',
            '\u{e01ef}',
        ] {
            assert!(is_modifier(c), "{c:?}");
            assert_eq!(single_line(&format!("{c}{c}")), "", "{c:?}");
            assert_eq!(single_line(&format!("a {c}b")), "a b", "{c:?}");
            assert_eq!(plain_text(&format!("x<br>{c}y")), "x\ny", "{c:?}");
        }
    }

    #[test]
    fn blank_looking_names_are_told_apart() {
        for s in [
            "",
            " ",
            "\u{3164}",
            "\u{e0200}",
            "\u{2800}\u{2800}",
            "\u{200d}\u{fe0f}",
            "\u{115f} \u{7}",
        ] {
            assert!(looks_blank(s), "{s:?}");
        }
        for s in ["a", "\u{2800}a", "\u{2764}\u{fe0f}"] {
            assert!(!looks_blank(s), "{s:?}");
        }
        // The blank Braille pattern stays in text.
        assert_eq!(plain_text("a\u{2800}b"), "a\u{2800}b");
    }

    #[test]
    fn input_is_cut_at_the_cap_on_a_character_boundary() {
        let mut s = "a".repeat(MAX_INPUT - 1);
        s.push('é');
        s.push_str("tail");
        // 'é' straddles the cap, so it is dropped with everything after.
        assert_eq!(plain_text(&s), "a".repeat(MAX_INPUT - 1));
    }

    /// Each hostile shape must convert with linear work. The bytes every
    /// search looks at are counted, so a quadratic regression fails at
    /// once, whatever the build, instead of running for minutes.
    #[test]
    fn hostile_input_takes_linear_work() {
        let n = 64 * 1024;
        let shapes = [
            "<!--".repeat(n / 4),
            "&".repeat(n),
            "&a".repeat(n / 2),
            "&#".repeat(n / 2),
            "<a".repeat(n / 2),
            "<!x".repeat(n / 3),
            format!("<script>{}", "</a".repeat(n / 3)),
            format!("<script>{}>", "</scriptx".repeat(n / 9)),
            format!("{}>", "<a".repeat(n / 2)),
            format!("{}-->", "<!--".repeat(n / 4)),
            "a".repeat(n),
        ];
        for s in shapes {
            super::SCANNED.with(|c| c.set(0));
            let _ = super::convert(&s);
            let work = super::SCANNED.with(std::cell::Cell::get);
            // Two reverse searches, each byte in at most one forward
            // search, and a reference window per byte.
            let bound = s.len() * (4 + super::MAX_ENTITY + 2);
            assert!(work <= bound, "{:?}…: {work} > {bound}", &s[..12]);
        }
    }

    /// The same shapes at 1 MB, timed, as a check of the real cost.
    #[test]
    fn hostile_input_takes_linear_time() {
        let mb = 1 << 20;
        for s in [
            "<!--".repeat(mb / 4),
            "<a".repeat(mb / 2),
            format!("<script>{}", "</a".repeat(mb / 3)),
        ] {
            let t = std::time::Instant::now();
            let _ = super::convert(&s);
            let took = t.elapsed();
            assert!(
                took < std::time::Duration::from_secs(3),
                "{:?}…: {took:?}",
                &s[..12]
            );
        }
    }

    #[test]
    fn a_closing_tag_must_match_the_whole_name() {
        assert_eq!(plain_text("<script>a</scripts>b</SCRIPT >c"), "c");
        assert_eq!(plain_text("<style>a</style"), "");
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(plain_text("a\u{1b}[31mb\r\nc\u{0}d"), "a [31mb c d");
        assert_eq!(plain_text("&#27;x"), "x");
    }

    #[test]
    fn labels_are_cut_on_a_character_boundary() {
        assert_eq!(label("  Kite\u{200b}  Season ", 4), "Kite");
        assert_eq!(label("Kite Season", 5), "Kite", "no trailing space");
        assert_eq!(label("äöü", 2), "äö");
        assert_eq!(label("short", 64), "short");
    }

    #[test]
    fn list_names_are_shown_on_one_line_within_the_name_cap() {
        assert_eq!(list_label("\u{202e}Shelf\u{200f}\n A\u{7}"), "Shelf A");
        let long = "x".repeat(crate::MAX_LIST_NAME + 5);
        assert_eq!(list_label(&long).chars().count(), crate::MAX_LIST_NAME);
    }
}

/// Properties of the sanitiser over generated input: markup, references,
/// invisible and control characters, and plain text, mixed.
#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::{MAX_ENTITY, MAX_INPUT, convert, label, plain_text, single_line, tidy};

    /// Pieces the converter branches on, and characters it must remove.
    const PIECES: &[&str] = &[
        "<",
        ">",
        "/",
        "<br>",
        "<br/>",
        "<p>",
        "</p>",
        "<div>",
        "</div>",
        "<b>",
        "</b>",
        "<a href=\"x\">",
        "<script>",
        "</script>",
        "<style>",
        "</style>",
        "<!--",
        "-->",
        "<!x",
        "&",
        ";",
        "#",
        "&amp;",
        "&lt;",
        "&gt;",
        "&nbsp;",
        "&#38;",
        "&#x26;",
        "&#x202E;",
        "&#27;",
        "&#xFEFF;",
        "&#1114112;",
        "&hellip;",
        "&bogus;",
        "\n",
        "\r\n",
        " ",
        "\t",
        "\u{0}",
        "\u{1b}",
        "\u{85}",
        "\u{2028}",
        "\u{202e}",
        "\u{2066}",
        "\u{200b}",
        "\u{200d}",
        "\u{feff}",
        "\u{ad}",
        "\u{3164}",
        "\u{115f}",
        "\u{fe00}",
        "\u{fe0f}",
        "\u{fffa}",
        "\u{e0041}",
        "\u{e0100}",
        "\u{180b}",
        "\u{17b4}",
        "\u{206a}",
        "\u{1d173}",
        "\u{2800}",
        "a",
        "Kite",
        "é",
        "語",
        "\u{2764}",
    ];

    fn markup() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            3 => proptest::sample::select(PIECES).prop_map(str::to_owned),
            1 => any::<char>().prop_map(String::from),
        ];
        proptest::collection::vec(piece, 0..120).prop_map(|p| p.concat())
    }

    /// Characters that must never come out, listed here rather than taken
    /// from the code under test: bidirectional controls, zero-width
    /// spaces and non-joiners, word joiners, the byte order mark, tag
    /// characters and the blank fillers.
    fn dangerous(c: char) -> bool {
        matches!(
            c,
            '\u{061c}'
                | '\u{200b}'
                | '\u{200c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'
                | '\u{202b}'
                | '\u{202c}'
                | '\u{202d}'
                | '\u{202e}'
                | '\u{2060}'
                | '\u{2066}'
                | '\u{2067}'
                | '\u{2068}'
                | '\u{2069}'
                | '\u{feff}'
                | '\u{e0001}'
                | '\u{e0020}'
                ..='\u{e007f}' | '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{00ad}'
        )
    }

    /// Joiners and selectors, which may only follow something visible.
    fn selector(c: char) -> bool {
        matches!(
            c,
            '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}' | '\u{180b}'..='\u{180d}' | '\u{180f}'
        )
    }

    /// No dangerous character, no control character but the line break,
    /// no selector at the start of a line or after a space, and no more
    /// than two line breaks in a row.
    fn assert_clean(out: &str) -> Result<(), TestCaseError> {
        let mut before: Option<char> = None;
        for c in out.chars() {
            prop_assert!(!dangerous(c), "{c:?} in {out:?}");
            prop_assert!(c == '\n' || !c.is_control(), "{c:?} in {out:?}");
            if selector(c) {
                prop_assert!(
                    before.is_some_and(|b| !b.is_whitespace()),
                    "{c:?} with nothing before it in {out:?}"
                );
            }
            before = Some(c);
        }
        prop_assert!(!out.contains("\n\n\n"), "{out:?}");
        prop_assert_eq!(out, out.trim());
        Ok(())
    }

    proptest! {
        #[test]
        fn plain_text_is_clean_bounded_and_already_tidy(html in markup()) {
            let out = plain_text(&html);
            assert_clean(&out)?;
            prop_assert!(out.len() <= html.len().min(MAX_INPUT));
            // Sanitising the output again changes nothing.
            prop_assert_eq!(tidy(&out), out.clone());
            // Text with no markup, references or line breaks (which HTML
            // reads as spaces) converts to itself.
            if !out.contains(['<', '&', '\n']) {
                prop_assert_eq!(plain_text(&out), out);
            }
        }

        #[test]
        fn input_past_the_cap_is_cut(html in markup(), pad in 0usize..8) {
            let long = format!("{}{html}", "a".repeat(MAX_INPUT - pad));
            let out = plain_text(&long);
            assert_clean(&out)?;
            prop_assert!(out.len() <= MAX_INPUT);
        }

        #[test]
        fn the_work_is_linear(html in markup()) {
            super::SCANNED.with(|c| c.set(0));
            let _ = convert(&html);
            let work = super::SCANNED.with(std::cell::Cell::get);
            prop_assert!(work <= html.len() * (4 + MAX_ENTITY + 2));
        }

        #[test]
        fn labels_are_one_clean_line_within_the_cap(s in markup(), max in 0usize..40) {
            let line = single_line(&s);
            assert_clean(&line)?;
            prop_assert!(!line.contains('\n'));
            prop_assert!(!line.contains("  "));
            prop_assert_eq!(single_line(&line), line.clone());

            let cut = label(&s, max);
            prop_assert!(cut.chars().count() <= max);
            prop_assert!(line.starts_with(&cut));
            prop_assert_eq!(label(&cut, max), cut);
        }
    }
}
