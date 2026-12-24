// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared helpers for reading untrusted XML: decoding, the reader set-up,
//! references and capped text buffers.

use std::borrow::Cow;

use domain::text::single_line;
use quick_xml::Reader;
use quick_xml::events::{BytesRef, BytesStart};

/// Decodes a document to text. UTF-8 (with or without a byte-order mark)
/// and UTF-16 with a byte-order mark are decoded exactly; a declaration
/// naming ISO-8859-1, Latin-1 or Windows-1252 is read as Latin-1. Anything
/// else is read as UTF-8, with invalid sequences replaced.
pub(crate) fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, u16::from_be_bytes);
    }
    if declares_latin1(bytes) {
        return bytes.iter().map(|&b| char::from(b)).collect();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&pair| unit(pair));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Whether the XML declaration (if any) names a single-byte Latin encoding.
fn declares_latin1(bytes: &[u8]) -> bool {
    let Some(head) = bytes.strip_prefix(b"<?xml") else {
        return false;
    };
    let end = head
        .windows(2)
        .position(|w| w == b"?>")
        .unwrap_or(0)
        .min(200);
    let decl = String::from_utf8_lossy(&head[..end]).to_ascii_lowercase();
    let Some(at) = decl.find("encoding") else {
        return false;
    };
    let value = decl[at + "encoding".len()..]
        .trim_start_matches([' ', '='])
        .trim_start_matches(['"', '\'']);
    [
        "iso-8859-1",
        "iso8859-1",
        "latin1",
        "latin-1",
        "windows-1252",
        "cp1252",
    ]
    .iter()
    .any(|name| value.starts_with(name))
}

/// A reader configured to be tolerant of common malformations: lone
/// ampersands, mismatched or unmatched end tags. It never reads a DTD:
/// `<!DOCTYPE>` arrives as one inert event, and entity references arrive
/// as events that [`push_reference`] resolves without any declarations.
pub(crate) fn reader(text: &str) -> Reader<&[u8]> {
    let mut reader = Reader::from_reader(text.as_bytes());
    let config = reader.config_mut();
    config.allow_dangling_amp = true;
    config.allow_unmatched_ends = true;
    config.check_end_names = false;
    config.expand_empty_elements = false;
    reader
}

/// Appends what a reference stands for: a character reference or one of
/// the five predefined entities. Any other entity is dropped, since no
/// declaration is ever read; this is what keeps entity expansion attacks
/// out.
pub(crate) fn push_reference(buffer: &mut Capped, reference: &BytesRef<'_>) {
    if let Ok(Some(c)) = reference.resolve_char_ref() {
        buffer.push_char(c);
    } else if let Some(text) = quick_xml::escape::resolve_predefined_entity(reference) {
        buffer.push_str(text);
    }
}

/// The value of an attribute by local name, with references resolved.
/// Malformed attributes are skipped.
pub(crate) fn attribute(tag: &BytesStart<'_>, name: &str, max: usize) -> Option<String> {
    for attr in tag.attributes().with_checks(false).flatten() {
        if attr.key.local_name().as_ref().eq_ignore_ascii_case(name) {
            let value = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()?;
            let mut capped = Capped::new(max);
            capped.push_str(value.trim());
            return Some(capped.finish());
        }
    }
    None
}

/// The local name of a tag, lower-cased for case-insensitive matching.
pub(crate) fn local_name(tag: &BytesStart<'_>) -> String {
    tag.local_name().as_ref().to_ascii_lowercase()
}

/// A text buffer that stops growing at a byte limit, cutting on a
/// character boundary. Text past the limit is discarded, not buffered.
#[derive(Debug)]
pub(crate) struct Capped {
    text: String,
    max: usize,
    full: bool,
}

impl Capped {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            text: String::new(),
            max,
            full: false,
        }
    }

    pub(crate) fn push_str(&mut self, s: &str) {
        if self.full {
            return;
        }
        let room = self.max - self.text.len();
        if s.len() <= room {
            self.text.push_str(s);
        } else {
            let mut cut = room;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            self.text.push_str(&s[..cut]);
            self.full = true;
        }
    }

    pub(crate) fn push_char(&mut self, c: char) {
        let mut utf8 = [0; 4];
        self.push_str(c.encode_utf8(&mut utf8));
    }

    /// The text on one line ([`single_line`]): surrounding whitespace
    /// removed, inner runs of whitespace and control characters (line
    /// breaks, escapes) collapsed to one space, and invisible characters
    /// (bidi controls, zero-width characters) removed.
    pub(crate) fn finish(self) -> String {
        single_line(&self.text)
    }
}

/// Removes markup from text that carries escaped HTML (Atom
/// `type="html"`): everything between `<` and `>` is dropped, and the
/// five predefined entities and numeric references are resolved once.
pub(crate) fn strip_html(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                plain.push(' ');
            }
            _ if !in_tag => plain.push(c),
            _ => {}
        }
    }
    let unescaped =
        quick_xml::escape::unescape(&plain).map_or_else(|_| plain.clone(), Cow::into_owned);
    // Cleaned again: a reference may have stood for a control character.
    single_line(&unescaped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_cuts_on_a_char_boundary() {
        let mut c = Capped::new(5);
        c.push_str("ab");
        c.push_str("cdé");
        c.push_str("more");
        assert_eq!(c.finish(), "abcd");
    }

    #[test]
    fn decodes_byte_order_marks_and_latin1() {
        assert_eq!(decode(b"\xEF\xBB\xBF<a/>"), "<a/>");
        assert_eq!(decode(b"\xFF\xFE<\0a\0/\0>\0"), "<a/>");
        assert_eq!(decode(b"\xFE\xFF\0<\0a\0/\0>"), "<a/>");
        let latin = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><t>caf\xE9</t>";
        assert!(decode(latin).ends_with("<t>caf\u{e9}</t>"));
        assert!(decode(b"<t>\xE9</t>").contains('\u{FFFD}'));
    }

    #[test]
    fn strips_html_markup() {
        assert_eq!(
            strip_html("<b>Sample</b> &amp; <i>Title</i>"),
            "Sample & Title"
        );
        assert_eq!(strip_html("a < b"), "a");
        assert_eq!(strip_html("a&#x1b;[2Jb&#x202e;c"), "a [2Jbc");
    }

    #[test]
    fn finished_text_has_no_controls_or_bidi() {
        let mut c = Capped::new(64);
        c.push_str("Sample\u{1b}[31m Title\u{202e}v01\u{200b}\n\u{3164}");
        assert_eq!(c.finish(), "Sample [31m Titlev01");
    }
}
