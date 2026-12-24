// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A single-line text field, on GPUI's input handler: typing and input
//! methods (composition is underlined until it is committed), a caret
//! that moves with the arrows, Home and End (by word with ctrl), a
//! selection made with shift or the mouse, ctrl-a, copy, cut and paste,
//! Enter to submit and Escape to cancel. Text longer than the field
//! scrolls to keep the caret in view.
//!
//! The caret moves by character, not by grapheme cluster: a letter with a
//! combining mark takes two steps. That avoids a segmentation crate for a
//! field that holds titles, names and pasted codes.
//!
//! A masked field, for pasted sign-in codes, shows one dot per character,
//! never copies its text out, tells input methods nothing of it, and wipes
//! it when cleared.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId,
    InteractiveElement, IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Pixels, Point, Render, ShapedLine, SharedString, Style, Styled,
    TextRun, UTF16Selection, UnderlineStyle, Window, div, fill, point, prelude::FluentBuilder as _,
    px, relative, size,
};

use zeroize::{Zeroize as _, Zeroizing};

use crate::theme::{Theme, with_alpha};

/// What the field reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldEvent {
    /// The text changed.
    Changed,
    /// Enter was pressed.
    Submit,
    /// Escape was pressed.
    Cancel,
}

/// How the field's box is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// The plain field.
    Plain,
    /// The prototype's search box.
    Search,
    /// A number box: the text centred while it fits.
    Centered,
}

/// The dot a masked field shows for each character.
const DOT: char = '•';

/// The field.
pub struct TextField {
    text: Zeroizing<String>,
    placeholder: SharedString,
    max_chars: usize,
    masked: bool,
    /// Drawn without its box, at this height and text size: for a field
    /// whose container draws the box, as the palette's.
    bare: Option<(Pixels, Pixels)>,
    /// Drawn as the prototype's search box: a search icon before the text,
    /// on the surface colour.
    look: Look,
    focus: FocusHandle,
    /// The selection in bytes of the text; empty is the caret.
    selected: Range<usize>,
    /// The caret is at the selection's start.
    reversed: bool,
    /// Text an input method is still composing.
    marked: Option<Range<usize>>,
    /// The mouse is held down in the field.
    selecting: bool,
    /// How far the text is scrolled left to keep the caret in view.
    scroll_x: Pixels,
    last_line: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Redraws the field when it gains or loses focus: its border and
    /// caret follow focus, and a screen drawn from its cache must not keep
    /// the old look. GPUI 0.3 redraws the whole window, caches bypassed,
    /// on every focus change today; this keeps the field right without
    /// leaning on that. Made at the first frame, which has the window.
    focus_watch: Vec<gpui::Subscription>,
    /// Whether the last frame drew the field focused, `None` before the
    /// first; for tests.
    #[cfg(test)]
    drawn_focused: Option<bool>,
}

impl EventEmitter<FieldEvent> for TextField {}

impl Focusable for TextField {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextField {
    /// An empty field that takes up to `max_chars` characters.
    pub fn new(placeholder: SharedString, max_chars: usize, cx: &mut Context<Self>) -> Self {
        Self {
            text: Zeroizing::new(String::new()),
            placeholder,
            max_chars,
            masked: false,
            bare: None,
            look: Look::Plain,
            focus: cx.focus_handle().tab_stop(true),
            selected: 0..0,
            reversed: false,
            marked: None,
            selecting: false,
            scroll_x: px(0.0),
            last_line: None,
            last_bounds: None,
            focus_watch: Vec::new(),
            #[cfg(test)]
            drawn_focused: None,
        }
    }

    /// Shows dots instead of the text, for secrets. The room for the
    /// longest text is reserved up front, so typing never moves it and
    /// leaves no copy behind; every copy it makes is wiped.
    #[must_use]
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self.text.reserve(self.max_chars.saturating_mul(4));
        self
    }

    /// Draws the field without its border and fill, `height` tall with
    /// text of `size`: its container draws the box.
    #[must_use]
    pub fn bare(mut self, height: Pixels, size: Pixels) -> Self {
        self.bare = Some((height, size));
        self
    }

    /// Where the text was last drawn, for tests.
    #[cfg(test)]
    pub(crate) fn drawn_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_bounds
    }

    /// Whether the last frame drew the field focused (its accent
    /// border), for tests.
    #[cfg(test)]
    pub(crate) fn drawn_focused(&self) -> Option<bool> {
        self.drawn_focused
    }

    /// Whether it draws no box of its own, for tests.
    #[cfg(test)]
    pub(crate) fn is_bare(&self) -> bool {
        self.bare.is_some()
    }

    /// Centres the text, the placeholder too, while it fits.
    #[must_use]
    pub fn centered(mut self) -> Self {
        self.look = Look::Centered;
        self
    }

    /// Draws the field as a search box: a search icon before the text, on
    /// the surface colour, as the prototype's `.search`.
    #[must_use]
    pub fn search(mut self) -> Self {
        self.look = Look::Search;
        self
    }

    /// Bytes reserved for the text, for tests.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.text.capacity()
    }

    /// What the field draws: the placeholder, the text, or dots.
    #[must_use]
    pub fn shown(&self) -> SharedString {
        if self.text.is_empty() {
            self.placeholder.clone()
        } else if self.masked {
            SharedString::from(DOT.to_string().repeat(self.text.chars().count()))
        } else {
            SharedString::from(self.text.as_str().to_owned())
        }
    }

    /// Empties the field, wiping the old text from memory.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.selected = 0..0;
        self.reversed = false;
        self.marked = None;
        self.scroll_x = px(0.0);
        if !self.text.is_empty() {
            // Wipes the whole buffer and keeps it, so the next text
            // lands in the same, wiped place.
            self.text.zeroize();
            cx.emit(FieldEvent::Changed);
            cx.notify();
        }
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The selection, in bytes of [`text`](Self::text); empty is the caret.
    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.selected.clone()
    }

    /// Types `s` over the selection, without line breaks or control
    /// characters, up to the limit.
    pub fn insert(&mut self, s: &str, cx: &mut Context<Self>) {
        let range = self.marked.clone().unwrap_or_else(|| self.selected.clone());
        self.replace(range, s, cx);
        self.marked = None;
    }

    /// Replaces `range` with `s`, cleaned and cut to the limit, and puts
    /// the caret after it. Returns the range the new text took.
    fn replace(&mut self, range: Range<usize>, s: &str, cx: &mut Context<Self>) -> Range<usize> {
        let range = self.clamp(range);
        let kept = self.text.chars().count() - self.text[range.clone()].chars().count();
        let room = self.max_chars.saturating_sub(kept);
        // A field is one line: a pasted line break (CR LF counts as one)
        // reads as a space, and any other control character is dropped.
        // Never more bytes than `s`, so the buffer is never moved.
        let mut clean: Zeroizing<String> = Zeroizing::new(String::with_capacity(s.len()));
        let mut chars = s.chars().peekable();
        let mut taken = 0;
        while let Some(c) = chars.next() {
            if taken == room {
                break;
            }
            let c = match c {
                '\r' if chars.peek() == Some(&'\n') => continue,
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            clean.push(c);
            taken += 1;
        }
        if clean.is_empty() && range.is_empty() {
            return range.start..range.start;
        }
        // In place: a masked field reserved room for its longest text.
        self.text.replace_range(range.clone(), &clean);
        let end = range.start + clean.len();
        self.selected = end..end;
        self.reversed = false;
        cx.emit(FieldEvent::Changed);
        cx.notify();
        range.start..end
    }

    /// `range` held to the text and to character boundaries.
    fn clamp(&self, range: Range<usize>) -> Range<usize> {
        let fit = |mut at: usize| {
            at = at.min(self.text.len());
            while !self.text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        let (a, b) = (fit(range.start), fit(range.end));
        a.min(b)..a.max(b)
    }

    fn caret(&self) -> usize {
        if self.reversed {
            self.selected.start
        } else {
            self.selected.end
        }
    }

    fn previous(&self, at: usize) -> usize {
        self.text[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..]
            .chars()
            .next()
            .map_or(self.text.len(), |c| at + c.len_utf8())
    }

    /// The word around `at`, or the run of spaces it is in.
    fn word_at(&self, at: usize) -> Range<usize> {
        let at = self.clamp(at..at).start;
        let space = |c: char| c.is_whitespace();
        let kind = self.text[at..]
            .chars()
            .next()
            .or_else(|| self.text[..at].chars().next_back())
            .is_some_and(space);
        let start = self.text[..at]
            .char_indices()
            .rev()
            .find(|(_, c)| space(*c) != kind)
            .map_or(0, |(i, c)| i + c.len_utf8());
        let end = self.text[at..]
            .char_indices()
            .find(|(_, c)| space(*c) != kind)
            .map_or(self.text.len(), |(i, _)| at + i);
        start..end
    }

    fn previous_word(&self, at: usize) -> usize {
        let before = &self.text[..at];
        let trimmed = before.trim_end();
        trimmed
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn next_word(&self, at: usize) -> usize {
        let after = &self.text[at..];
        let start = after.len() - after.trim_start().len();
        after[start..]
            .char_indices()
            .find(|(_, c)| c.is_whitespace())
            .map_or(self.text.len(), |(i, _)| at + start + i)
    }

    fn move_to(&mut self, at: usize, cx: &mut Context<Self>) {
        self.selected = at..at;
        self.reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, at: usize, cx: &mut Context<Self>) {
        if self.reversed {
            self.selected.start = at;
        } else {
            self.selected.end = at;
        }
        if self.selected.end < self.selected.start {
            self.reversed = !self.reversed;
            self.selected = self.selected.end..self.selected.start;
        }
        cx.notify();
    }

    /// Moves the caret to `at`, or the selection's moving end with shift.
    fn go(&mut self, at: usize, extend: bool, cx: &mut Context<Self>) {
        if extend {
            self.select_to(at, cx);
        } else {
            self.move_to(at, cx);
        }
    }

    fn delete(&mut self, forward: bool, word: bool, cx: &mut Context<Self>) {
        let mut range = self.selected.clone();
        if range.is_empty() {
            let at = self.caret();
            let to = match (forward, word) {
                (false, false) => self.previous(at),
                (false, true) => self.previous_word(at),
                (true, false) => self.next(at),
                (true, true) => self.next_word(at),
            };
            range = at.min(to)..at.max(to);
        }
        if !range.is_empty() {
            self.replace(range, "", cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if !self.masked && !self.selected.is_empty() {
            let text = self.text[self.selected.clone()].to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = k.modifiers;
        let word = m.control || m.alt;
        let command = m.control || m.platform;
        let extend = m.shift;
        let composing = self.marked.is_some();
        match k.key.as_str() {
            // While an input method composes, Enter and Escape are its
            // own: they neither submit nor reach the text.
            "enter" | "escape" if composing => {}
            "enter" => cx.emit(FieldEvent::Submit),
            "escape" => cx.emit(FieldEvent::Cancel),
            "backspace" => self.delete(false, word, cx),
            "delete" => self.delete(true, word, cx),
            "left" => {
                let at = if !extend && !self.selected.is_empty() {
                    self.selected.start
                } else if word {
                    self.previous_word(self.caret())
                } else {
                    self.previous(self.caret())
                };
                self.go(at, extend, cx);
            }
            "right" => {
                let at = if !extend && !self.selected.is_empty() {
                    self.selected.end
                } else if word {
                    self.next_word(self.caret())
                } else {
                    self.next(self.caret())
                };
                self.go(at, extend, cx);
            }
            "home" => self.go(0, extend, cx),
            "end" => self.go(self.text.len(), extend, cx),
            "a" if command => {
                self.selected = 0..self.text.len();
                self.reversed = false;
                cx.notify();
            }
            "c" if command => self.copy(cx),
            "x" if command => {
                if !self.masked {
                    self.copy(cx);
                    self.delete(false, false, cx);
                }
            }
            "v" if command => {
                if let Some(text) = cx
                    .read_from_clipboard()
                    .as_ref()
                    .and_then(ClipboardItem::text)
                    .map(Zeroizing::new)
                {
                    self.insert(&text, cx);
                }
            }
            // Anything else typed goes to the input handler.
            _ => return,
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        // A double click picks the word under the pointer, a triple click
        // the whole text. A masked field has no words to show.
        if event.click_count >= 3 || (event.click_count == 2 && self.masked) {
            self.selected = 0..self.text.len();
            self.reversed = false;
            cx.notify();
            return;
        }
        if event.click_count == 2 {
            let at = self.glyph_at(event.position);
            self.selected = self.word_at(at);
            self.reversed = false;
            cx.notify();
            return;
        }
        self.selecting = true;
        let at = self.index_at(event.position);
        self.go(at, event.modifiers.shift, cx);
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.selecting {
            let at = self.index_at(event.position);
            self.select_to(at, cx);
        }
    }

    /// The text index under the window point `p`.
    fn index_at(&self, p: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_line.as_ref()) else {
            return self.text.len();
        };
        if self.text.is_empty() {
            return 0;
        }
        let x = p.x - bounds.left() + self.scroll_x;
        self.text_index(line.closest_index_for_x(x))
    }

    /// The text index of the character under the window point `p`: the
    /// glyph the pointer is on, not the caret boundary nearest to it, so a
    /// double click on the right half of a word's last letter still picks
    /// that word.
    fn glyph_at(&self, p: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_line.as_ref()) else {
            return self.text.len();
        };
        let x = p.x - bounds.left() + self.scroll_x;
        line.index_for_x(x)
            .map_or(self.text.len(), |at| self.text_index(at))
    }

    /// The index in [`shown`](Self::shown) of text index `at`.
    fn to_shown(&self, at: usize) -> usize {
        if self.masked {
            self.text[..at].chars().count() * DOT.len_utf8()
        } else {
            at
        }
    }

    /// The text index of index `at` in [`shown`](Self::shown).
    fn text_index(&self, at: usize) -> usize {
        if self.masked {
            let chars = at / DOT.len_utf8();
            self.text
                .char_indices()
                .nth(chars)
                .map_or(self.text.len(), |(i, _)| i)
        } else {
            // An index from the platform may be stale after an edit.
            self.clamp(at..at).start
        }
    }

    fn to_utf16(&self, at: usize) -> usize {
        self.text[..at].encode_utf16().count()
    }

    fn index_of_utf16(&self, at: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.text.char_indices() {
            if units >= at {
                return i;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.to_utf16(r.start)..self.to_utf16(r.end)
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.index_of_utf16(r.start)..self.index_of_utf16(r.end)
    }
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // A secret is not read back, not even by an input method.
        if self.masked {
            return None;
        }
        let range = self.range_from_utf16(&range);
        adjusted.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected),
            reversed: self.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|r| self.range_from_utf16(&r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        self.replace(range, text, cx);
        self.marked = None;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|r| self.range_from_utf16(&r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let taken = self.replace(range, text, cx);
        self.marked = (!taken.is_empty()).then(|| taken.clone());
        if let Some(sel) = selected {
            // The input method's selection is relative to the new text.
            let base = self.to_utf16(taken.start);
            let inside = self.range_from_utf16(&(base + sel.start..base + sel.end));
            self.selected = self.clamp(inside.start.max(taken.start)..inside.end.min(taken.end));
        }
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_line.as_ref()?;
        let range = self.range_from_utf16(&range);
        let x = |at: usize| bounds.left() + line.x_for_index(self.to_shown(at)) - self.scroll_x;
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.last_bounds?.localize(&p)?;
        Some(self.to_utf16(self.index_at(p)))
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.to_utf16(self.text.len()))
    }
}

/// The line of text, the selection and the caret, which also hands typed
/// text to the field.
struct TextLine {
    field: Entity<TextField>,
}

/// What [`TextLine`] paints.
struct Painted {
    line: ShapedLine,
    selection: Option<gpui::PaintQuad>,
    caret: Option<gpui::PaintQuad>,
    scroll_x: Pixels,
}

impl Element for TextLine {
    type RequestLayoutState = ();
    type PrepaintState = Painted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        // Beside a leading icon it takes the room that is left.
        style.min_size.width = px(0.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let field = self.field.read(cx);
        let style = window.text_style();
        let shown = field.shown();
        let empty = field.text.is_empty();
        let run = TextRun {
            len: shown.len(),
            font: style.font(),
            color: if empty { c.text_muted } else { c.text }.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match field.marked.as_ref().filter(|_| !empty) {
            Some(marked) => {
                let (a, b) = (field.to_shown(marked.start), field.to_shown(marked.end));
                [
                    TextRun {
                        len: a,
                        ..run.clone()
                    },
                    TextRun {
                        len: b - a,
                        underline: Some(UnderlineStyle {
                            color: Some(run.color),
                            thickness: px(1.0),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: shown.len() - b,
                        ..run
                    },
                ]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect()
            }
            None => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(shown, font_size, &runs, None);
        let x = |at: usize| {
            if empty {
                px(0.0)
            } else {
                line.x_for_index(field.to_shown(at))
            }
        };
        // Keep the caret in view: scroll as little as needed.
        let caret_x = x(field.caret());
        let width = bounds.size.width - px(2.0);
        let mut scroll_x = field.scroll_x;
        if caret_x - scroll_x > width {
            scroll_x = caret_x - width;
        } else if caret_x < scroll_x {
            scroll_x = caret_x;
        }
        scroll_x = scroll_x.min((line.width - width).max(px(0.0))).max(px(0.0));
        if field.look == Look::Centered && line.width <= width {
            // A negative scroll moves the whole line right, so the
            // caret, the selection and the mouse follow it.
            scroll_x = (line.width - width) / 2.0;
        }
        let left = bounds.left() - scroll_x;
        let selection = (!field.selected.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(left + x(field.selected.start), bounds.top()),
                    point(left + x(field.selected.end), bounds.bottom()),
                ),
                with_alpha(c.accent, 0.3),
            )
        });
        let caret = field.selected.is_empty().then(|| {
            fill(
                Bounds::new(
                    point(left + caret_x, bounds.top()),
                    size(px(1.5), bounds.size.height),
                ),
                c.accent,
            )
        });
        Painted {
            line,
            selection,
            caret,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut Self::RequestLayoutState,
        painted: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.field.clone()),
            cx,
        );
        let origin = point(bounds.left() - painted.scroll_x, bounds.top());
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            if let Some(selection) = painted.selection.take() {
                window.paint_quad(selection);
            }
            let _ = painted.line.paint(
                origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            if focus.is_focused(window)
                && let Some(caret) = painted.caret.take()
            {
                window.paint_quad(caret);
            }
        });
        let line = painted.line.clone();
        let scroll_x = painted.scroll_x;
        self.field.update(cx, |field, _| {
            field.last_line = Some(line);
            field.last_bounds = Some(bounds);
            field.scroll_x = scroll_x;
        });
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_watch.is_empty() {
            self.focus_watch = vec![
                cx.on_focus(&self.focus, window, |_, _, cx| cx.notify()),
                cx.on_blur(&self.focus, window, |_, _, cx| cx.notify()),
            ];
        }
        let theme = Theme::get(cx);
        let c = theme.colors;
        let focused = self.focus.is_focused(window);
        let search = self.look == Look::Search;
        #[cfg(test)]
        {
            self.drawn_focused = Some(focused);
        }
        div()
            .id("text-field")
            .track_focus(&self.focus)
            .key_context("TextField")
            .on_key_down(cx.listener(|this, e, _, cx| this.key_down(e, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e, _, cx| this.mouse_down(e, cx)),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_mouse_move(cx.listener(|this, e, _, cx| this.mouse_move(e, cx)))
            .flex()
            .items_center()
            .overflow_hidden()
            .line_height(relative(theme.line.base))
            .cursor(CursorStyle::IBeam)
            .when(search, |d| {
                d.gap(theme.spacing.sm).child(super::icons::icon(
                    super::icons::Icon::Search,
                    16.0,
                    c.text_muted,
                ))
            })
            .map(|d| match self.bare {
                Some((height, size)) => d.h(height).w_full().text_size(size),
                None => d
                    .h(theme.layout.control)
                    .px(theme.spacing.md)
                    .rounded(theme.radii.lg)
                    .border_1()
                    .border_color(match (focused, search) {
                        (true, _) => c.accent,
                        (false, true) => c.border,
                        (false, false) => c.border_strong,
                    })
                    .bg(if search { c.surface } else { c.background })
                    .text_size(theme.text.body)
                    .when(!focused, |d| d.hover(move |s| s.border_color(c.text_muted))),
            })
            .child(TextLine { field: cx.entity() })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    fn field(
        max: usize,
        masked: bool,
        cx: &mut TestAppContext,
    ) -> (Entity<TextField>, &mut VisualTestContext) {
        cx.update(|cx| cx.set_global(Theme::shelf_dark("sans-serif".into())));
        let (field, cx) = cx.add_window_view(move |_, cx| {
            let f = TextField::new("Name".into(), max, cx);
            if masked { f.masked() } else { f }
        });
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.run_until_parked();
        (field, cx)
    }

    /// Draws its field from the view cache, as the app's screens are.
    struct Cached(Entity<TextField>);

    impl Render for Cached {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0
                .clone()
                .cached(gpui::StyleRefinement::default().size_full())
        }
    }

    /// The look the user sees. It holds without the field's focus watch
    /// too, as long as GPUI redraws the window on a focus change.
    #[gpui::test]
    fn a_cached_field_redraws_when_it_gains_or_loses_focus(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::shelf_dark("sans-serif".into())));
        let field = gpui::AppContext::new(cx, |cx| TextField::new("Name".into(), 8, cx));
        let inner = field.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Cached(inner));
        // Focus events only reach an active window.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let drawn = |cx: &mut VisualTestContext| field.read_with(cx, |f, _| f.drawn_focused);
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.run_until_parked();
        assert_eq!(drawn(cx), Some(true), "drawn focused");
        let other = cx.update(|_, cx| cx.focus_handle());
        cx.update(|window, cx| window.focus(&other, cx));
        cx.run_until_parked();
        assert_eq!(
            drawn(cx),
            Some(false),
            "drawn unfocused, not left from the cache"
        );
    }

    #[gpui::test]
    fn typing_backspace_and_the_limit(cx: &mut TestAppContext) {
        let (field, cx) = field(5, false, cx);
        cx.simulate_input("Shelf A");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "Shelf"));
        cx.simulate_keystrokes("backspace backspace");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "She"));
    }

    #[gpui::test]
    fn the_caret_moves_and_typing_goes_where_it_is(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("abcd");
        cx.simulate_keystrokes("left left");
        cx.simulate_input("X");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "abXcd"));
        cx.simulate_keystrokes("home");
        cx.simulate_input("Z");
        cx.simulate_keystrokes("end delete");
        cx.simulate_input("!");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "ZabXcd!"));
        cx.simulate_keystrokes("home right delete");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "ZbXcd!"));
    }

    #[gpui::test]
    fn a_selection_is_replaced_copied_and_cut(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("kite season");
        cx.simulate_keystrokes("shift-home");
        field.read_with(cx, |f, _| assert_eq!(f.selection(), 0..11));
        cx.simulate_keystrokes("shift-right shift-right ctrl-c");
        field.read_with(cx, |f, _| assert_eq!(f.selection(), 2..11));
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("te season")
        );
        cx.simulate_keystrokes("ctrl-x");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "ki"));
        cx.simulate_keystrokes("ctrl-v ctrl-a");
        cx.simulate_input("new");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "new"));
        cx.simulate_keystrokes("ctrl-left");
        cx.simulate_input("a ");
        cx.simulate_keystrokes("ctrl-right ctrl-backspace");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "a "));
    }

    #[gpui::test]
    fn an_input_method_composes_then_commits(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("ab");
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "か", Some(1..1), window, cx);
            });
        });
        field.read_with(cx, |f, _| {
            assert_eq!(f.text(), "abか");
            assert_eq!(f.marked, Some(2..5));
        });
        // Enter belongs to the input method while it composes.
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                assert_eq!(f.marked_text_range(window, cx), Some(2..3));
                f.replace_text_in_range(None, "漢字", window, cx);
            });
        });
        field.read_with(cx, |f, _| {
            assert_eq!(f.text(), "ab漢字");
            assert_eq!(f.marked, None);
            assert_eq!(f.selection(), 8..8);
        });
        // UTF-16 offsets count a character outside the BMP as two.
        cx.simulate_input("😀");
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                assert_eq!(f.text_length_utf16(window, cx), Some(6));
                let mut adjusted = None;
                let text = f.text_for_range(4..6, &mut adjusted, window, cx);
                assert_eq!(text.as_deref(), Some("😀"));
            });
        });
    }

    #[gpui::test]
    fn a_masked_field_never_draws_its_text_and_clears(cx: &mut TestAppContext) {
        let (field, cx) = field(64, true, cx);
        cx.simulate_input("secret-code");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "secret-code"));
        field.read_with(cx, |f, _| {
            assert!(f.shown().chars().all(|c| c == DOT), "{}", f.shown());
        });
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert!(
            cx.read_from_clipboard().is_none(),
            "a secret is never copied"
        );
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                let mut adjusted = None;
                assert!(f.text_for_range(0..3, &mut adjusted, window, cx).is_none());
            });
        });
        field.update(cx, super::TextField::clear);
        field.read_with(cx, |f, _| assert_eq!(f.text(), ""));
    }

    #[gpui::test]
    fn a_masked_field_never_moves_its_text(cx: &mut TestAppContext) {
        let (field, cx) = field(64, true, cx);
        let reserved = field.read_with(cx, |f, _| f.capacity());
        assert!(reserved >= 64 * 4, "room for the longest text: {reserved}");
        // Multi-byte characters, past the limit, some typed in the middle.
        cx.simulate_input(&"é".repeat(40));
        cx.simulate_keystrokes("home right right");
        cx.simulate_input(&"ü".repeat(60));
        field.read_with(cx, |f, _| {
            assert_eq!(f.text().chars().count(), 64);
            assert_eq!(f.capacity(), reserved, "no reallocation, so no stray copy");
        });
        field.update(cx, super::TextField::clear);
        field.read_with(cx, |f, _| assert_eq!(f.capacity(), reserved));
    }

    #[gpui::test]
    fn long_text_scrolls_to_keep_the_caret_in_view(cx: &mut TestAppContext) {
        let (field, cx) = field(500, false, cx);
        cx.simulate_resize(gpui::size(px(200.0), px(100.0)));
        cx.simulate_input(&"wide text ".repeat(20));
        cx.run_until_parked();
        let (scrolled, bounds) = field.read_with(cx, |f, _| (f.scroll_x, f.last_bounds));
        let bounds = bounds.expect("drawn");
        assert!(scrolled > px(0.0), "scrolled to the end");
        let line = field
            .read_with(cx, |f, _| f.last_line.clone())
            .expect("shaped");
        let caret = line.width - scrolled;
        assert!(
            caret <= bounds.size.width,
            "the caret shows: {caret:?} {bounds:?}"
        );
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert_eq!(field.read_with(cx, |f, _| f.scroll_x), px(0.0));
    }

    #[gpui::test]
    fn enter_and_escape_are_reported(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&field, move |_, e: &FieldEvent, _| {
                sink.borrow_mut().push(*e);
            })
            .detach();
        });
        cx.simulate_input("a");
        cx.simulate_keystrokes("enter escape");
        assert_eq!(
            *seen.borrow(),
            [FieldEvent::Changed, FieldEvent::Submit, FieldEvent::Cancel]
        );
    }

    #[gpui::test]
    fn the_caret_steps_over_whole_characters(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("a漢😀b");
        cx.simulate_keystrokes("left left");
        cx.simulate_input("X");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "a漢X😀b"));
        cx.simulate_keystrokes("left left");
        cx.simulate_input("Y");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "aY漢X😀b"));
        cx.simulate_keystrokes("end left backspace backspace");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "aY漢b"));
        cx.simulate_keystrokes("left backspace");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "a漢b"));
    }

    #[gpui::test]
    fn a_utf16_range_after_an_emoji_lands_on_its_character(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("😀a");
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                let mut adjusted = None;
                let text = f.text_for_range(2..3, &mut adjusted, window, cx);
                assert_eq!(text.as_deref(), Some("a"));
            });
        });
    }

    #[gpui::test]
    fn a_stale_index_inside_a_character_is_held_to_its_start(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("漢字");
        field.read_with(cx, |f, _| {
            assert_eq!(f.text_index(1), 0);
            assert_eq!(f.text_index(4), 3);
            assert_eq!(f.text_index(99), 6);
        });
    }

    #[gpui::test]
    fn enter_while_composing_is_not_a_submit(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&field, move |_, e: &FieldEvent, _| {
                sink.borrow_mut().push(*e);
            })
            .detach();
        });
        cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "か", Some(1..1), window, cx);
            });
        });
        cx.simulate_keystrokes("enter escape");
        assert!(
            !seen.borrow().contains(&FieldEvent::Submit),
            "{:?}",
            seen.borrow()
        );
        assert!(
            !seen.borrow().contains(&FieldEvent::Cancel),
            "{:?}",
            seen.borrow()
        );
    }

    #[gpui::test]
    fn pasted_line_breaks_become_spaces(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            "one\ntwo\r\nthree\tfour".into(),
        ));
        cx.simulate_keystrokes("ctrl-v");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "one two threefour"));
    }

    #[gpui::test]
    fn a_double_click_picks_a_word_and_a_triple_click_all(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("kite season");
        cx.run_until_parked();
        let at = field.read_with(cx, |f, _| {
            let bounds = f.last_bounds.expect("drawn");
            let line = f.last_line.as_ref().expect("shaped");
            gpui::point(bounds.left() + line.x_for_index(7), bounds.center().y)
        });
        let click = |count: usize, cx: &mut VisualTestContext| {
            cx.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::none(),
                click_count: count,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::none(),
                click_count: count,
            });
        };
        click(1, cx);
        click(2, cx);
        field.read_with(cx, |f, _| assert_eq!(f.selection(), 5..11));
        click(3, cx);
        field.read_with(cx, |f, _| assert_eq!(f.selection(), 0..11));
    }

    #[gpui::test]
    fn a_double_click_on_a_words_last_letter_picks_that_word(cx: &mut TestAppContext) {
        let (field, cx) = field(64, false, cx);
        cx.simulate_input("kite season");
        cx.run_until_parked();
        // Three quarters into the "e" of "kite": the nearest caret boundary
        // is after it, on the space, but the glyph under the pointer is "e".
        let at = field.read_with(cx, |f, _| {
            let bounds = f.last_bounds.expect("drawn");
            let line = f.last_line.as_ref().expect("shaped");
            let (from, to) = (line.x_for_index(3), line.x_for_index(4));
            gpui::point(bounds.left() + from + (to - from) * 0.75, bounds.center().y)
        });
        for count in [1, 2] {
            cx.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::none(),
                click_count: count,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::none(),
                click_count: count,
            });
        }
        field.read_with(cx, |f, _| assert_eq!(f.selection(), 0..4));
    }
}
