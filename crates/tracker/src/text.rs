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

/// `html` as plain text.
///
/// - `<br>` is a line break; `<p>`, `</p>`, `<div>` and `</div>` start a
///   paragraph. Line breaks in the source are spaces, as in HTML.
/// - Other tags are removed. A `<` that does not start a tag is text.
/// - `&amp;`, `&#38;` and `&#x26;` style references are decoded; unknown
///   ones are kept as written.
/// - Control characters become spaces; runs of spaces become one; each
///   line is trimmed, and there are at most two line breaks in a row.
#[must_use]
pub fn plain_text(html: &str) -> String {
    let mut raw = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(tag) = Tag::read(rest)
        {
            rest = &rest[tag.len..];
            match tag.name.as_str() {
                "br" => raw.push('\n'),
                "p" | "div" => raw.push_str("\n\n"),
                "script" | "style" if !tag.closing => {
                    rest = skip_to_close(rest, &tag.name);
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

struct Tag {
    /// Lower case; empty for comments and declarations.
    name: String,
    closing: bool,
    /// Bytes from `<` to `>` inclusive.
    len: usize,
}

impl Tag {
    /// The tag at the start of `s`, or `None` when the `<` is text.
    fn read(s: &str) -> Option<Self> {
        let after = &s[1..];
        if let Some(comment) = after.strip_prefix("!--") {
            let end = comment.find("-->")?;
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
        let end = after.find('>')?;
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

/// `s` after the closing tag of `name`, or empty when there is none.
fn skip_to_close<'a>(s: &'a str, name: &str) -> &'a str {
    let mut at = 0;
    while let Some(i) = s[at..].find("</") {
        let start = at + i;
        if let Some(tag) = Tag::read(&s[start..])
            && tag.closing
            && tag.name == name
        {
            return &s[start + tag.len..];
        }
        at = start + 2;
    }
    ""
}

/// The character reference at the start of `s` and its length in bytes.
fn entity(s: &str) -> Option<(char, usize)> {
    let semi = s[1..].find(';')? + 1;
    if semi > MAX_ENTITY + 2 {
        return None;
    }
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

/// Whitespace and control characters made tidy, as [`plain_text`] says.
fn tidy(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let mut out = String::with_capacity(line.len());
        let mut space = false;
        for c in line.chars() {
            if c.is_whitespace() || c.is_control() {
                space = true;
            } else {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(c);
            }
        }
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
    use super::plain_text;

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
    fn a_lone_angle_bracket_is_text() {
        assert_eq!(plain_text("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
        assert_eq!(plain_text("x <3 y"), "x <3 y");
        assert_eq!(plain_text("unclosed <b tag"), "unclosed <b tag");
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(plain_text("a\u{1b}[31mb\r\nc\u{0}d"), "a [31mb c d");
        assert_eq!(plain_text("&#27;x"), "x");
    }
}
