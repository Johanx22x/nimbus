// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The multi-line variant of the text field ([`super::input`]): the
//! same editing, input methods and clipboard, with line breaks. Enter
//! starts a new line and Ctrl+Enter submits; the arrows move by
//! character and, up and down, by visual row, keeping the column; Home
//! and End go to the row's line's ends, with Ctrl to the text's. Long
//! lines wrap at the field's width. Past [`TextArea::rows`] rows the
//! field scrolls on its own, with the app's scrollbar, and keeps the
//! caret in view.

use std::ops::Range;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable,
    GlobalElementId, InteractiveElement, IntoElement, KeyDownEvent, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Style, Styled, TextRun, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, div, fill, point, px, relative, size,
};

use super::input::FieldEvent;
use crate::theme::{Theme, with_alpha};

/// The field.
pub struct TextArea {
    text: String,
    placeholder: SharedString,
    max_chars: usize,
    rows: usize,
    focus: FocusHandle,
    selected: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    selecting: bool,
    /// The column up and down keep, from where they started.
    goal_x: Option<Pixels>,
    /// The caret moved: bring it into view at the next frame.
    reveal: bool,
    scroll: ScrollHandle,
    /// The last frame's lines, one per hard line, with their top.
    laid: Vec<(Pixels, WrappedLine)>,
    last_bounds: Option<Bounds<Pixels>>,
    line_height: Pixels,
}

impl EventEmitter<FieldEvent> for TextArea {}

impl Focusable for TextArea {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextArea {
    /// An empty field of up to `max_chars` characters, `rows` rows tall
    /// at most before it scrolls.
    pub fn new(
        placeholder: SharedString,
        max_chars: usize,
        rows: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            text: String::new(),
            placeholder,
            max_chars,
            rows: rows.max(1),
            focus: cx.focus_handle().tab_stop(true),
            selected: 0..0,
            reversed: false,
            marked: None,
            selecting: false,
            goal_x: None,
            reveal: false,
            scroll: ScrollHandle::new(),
            laid: Vec::new(),
            last_bounds: None,
            line_height: px(20.0),
        }
    }

    /// The most rows shown before it scrolls.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The selection, in bytes; empty is the caret.
    #[must_use]
    pub fn selection(&self) -> Range<usize> {
        self.selected.clone()
    }

    /// The field's own scroll, for tests.
    #[cfg(test)]
    pub(crate) fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Replaces the whole text, the caret at its end.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let all = 0..self.text.len();
        self.replace(all, text, cx);
    }

    /// Empties the field.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_text("", cx);
    }

    /// Types `s` over the selection, up to the limit.
    pub fn insert(&mut self, s: &str, cx: &mut Context<Self>) {
        let range = self.marked.clone().unwrap_or_else(|| self.selected.clone());
        self.replace(range, s, cx);
        self.marked = None;
    }

    fn replace(&mut self, range: Range<usize>, s: &str, cx: &mut Context<Self>) -> Range<usize> {
        let range = self.clamp(range);
        let kept = self.text.chars().count() - self.text[range.clone()].chars().count();
        let room = self.max_chars.saturating_sub(kept);
        // Line breaks stay, CR LF as one; tabs too; other control
        // characters are dropped.
        let mut clean = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        let mut taken = 0;
        while let Some(c) = chars.next() {
            if taken == room {
                break;
            }
            let c = match c {
                '\r' if chars.peek() == Some(&'\n') => continue,
                '\r' | '\u{2028}' | '\u{2029}' => '\n',
                '\n' | '\t' => c,
                c if c.is_control() => continue,
                c => c,
            };
            clean.push(c);
            taken += 1;
        }
        if clean.is_empty() && range.is_empty() {
            return range.start..range.start;
        }
        self.text.replace_range(range.clone(), &clean);
        let end = range.start + clean.len();
        self.selected = end..end;
        self.reversed = false;
        self.goal_x = None;
        self.reveal = true;
        cx.emit(FieldEvent::Changed);
        cx.notify();
        range.start..end
    }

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

    fn previous_word(&self, at: usize) -> usize {
        let trimmed = self.text[..at].trim_end();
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

    /// The start and end of the hard line holding `at`.
    fn line_ends(&self, at: usize) -> Range<usize> {
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |i| at + i);
        start..end
    }

    fn go(&mut self, at: usize, extend: bool, cx: &mut Context<Self>) {
        if extend {
            if self.reversed {
                self.selected.start = at;
            } else {
                self.selected.end = at;
            }
            if self.selected.end < self.selected.start {
                self.reversed = !self.reversed;
                self.selected = self.selected.end..self.selected.start;
            }
        } else {
            self.selected = at..at;
            self.reversed = false;
        }
        self.reveal = true;
        cx.notify();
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
        if !self.selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.text[self.selected.clone()].to_owned(),
            ));
        }
    }

    /// The hard line `at` is on, as an index into the last frame's lines,
    /// and where that line starts in the text.
    fn line_of(&self, at: usize) -> (usize, usize) {
        let ix = self.text[..at].matches('\n').count();
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        (ix, start)
    }

    /// Where the caret at `at` sits, from the text's top left, as last
    /// drawn.
    fn position(&self, at: usize) -> Option<Point<Pixels>> {
        let (ix, start) = self.line_of(at);
        let (top, line) = self.laid.get(ix)?;
        let p = line.position_for_index(at - start, self.line_height)?;
        Some(point(p.x, *top + p.y))
    }

    /// The text index closest to `p`, from the text's top left.
    fn index_at_local(&self, p: Point<Pixels>) -> usize {
        if self.laid.is_empty() {
            return self.text.len();
        }
        let ix = self
            .laid
            .iter()
            .rposition(|(top, _)| *top <= p.y)
            .unwrap_or(0);
        let (top, line) = &self.laid[ix];
        let start: usize = self.text.split('\n').take(ix).map(|l| l.len() + 1).sum();
        let local = point(p.x.max(px(0.0)), (p.y - *top).max(px(0.0)));
        let i = match line.closest_index_for_position(local, self.line_height) {
            Ok(i) | Err(i) => i,
        };
        self.clamp(start + i..start + i).start
    }

    /// The text index under the window point `p`.
    fn index_at(&self, p: Point<Pixels>) -> usize {
        match self.last_bounds {
            Some(b) => self.index_at_local(p - b.origin),
            None => self.text.len(),
        }
    }

    /// One visual row up or down from the caret, keeping the column.
    fn vertical(&mut self, down: bool, extend: bool, cx: &mut Context<Self>) {
        let at = self.caret();
        let Some(p) = self.position(at) else {
            return;
        };
        let x = *self.goal_x.get_or_insert(p.x);
        let y = if down {
            p.y + self.line_height
        } else {
            p.y - self.line_height
        };
        let total = self
            .laid
            .last()
            .map_or(px(0.0), |(top, l)| *top + l.size(self.line_height).height);
        let to = if y < px(0.0) {
            0
        } else if y >= total {
            self.text.len()
        } else {
            self.index_at_local(point(x, y + self.line_height / 2.0))
        };
        let goal = self.goal_x;
        self.go(to, extend, cx);
        self.goal_x = goal;
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = k.modifiers;
        let word = m.control || m.alt;
        let command = m.control || m.platform;
        let extend = m.shift;
        let composing = self.marked.is_some();
        match k.key.as_str() {
            "enter" | "escape" if composing => {}
            "enter" if command => cx.emit(FieldEvent::Submit),
            "enter" => self.insert("\n", cx),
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
            "up" => self.vertical(false, extend, cx),
            "down" => self.vertical(true, extend, cx),
            "home" if command => self.go(0, extend, cx),
            "end" if command => self.go(self.text.len(), extend, cx),
            "home" => self.go(self.line_ends(self.caret()).start, extend, cx),
            "end" => self.go(self.line_ends(self.caret()).end, extend, cx),
            "a" if command => {
                self.selected = 0..self.text.len();
                self.reversed = false;
                cx.notify();
            }
            "c" if command => self.copy(cx),
            "x" if command => {
                self.copy(cx);
                self.delete(false, false, cx);
            }
            "v" if command => {
                if let Some(text) = cx
                    .read_from_clipboard()
                    .as_ref()
                    .and_then(ClipboardItem::text)
                {
                    self.insert(&text, cx);
                }
            }
            // Tab moves focus; anything else typed goes to the input
            // handler.
            _ => return,
        }
        cx.stop_propagation();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if event.click_count >= 3 {
            self.selected = self.line_ends(self.index_at(event.position));
            self.reversed = false;
            cx.notify();
            return;
        }
        self.selecting = true;
        let at = self.index_at(event.position);
        self.goal_x = None;
        self.go(at, event.modifiers.shift, cx);
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.selecting {
            let at = self.index_at(event.position);
            self.go(at, true, cx);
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

impl EntityInputHandler for TextArea {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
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
            let base = self.to_utf16(taken.start);
            let inside = self.range_from_utf16(&(base + sel.start..base + sel.end));
            self.selected = self.clamp(inside.start.max(taken.start)..inside.end.min(taken.end));
        }
        cx.notify();
    }

    /// The bounds of `range` on its own row: its start's row, so a
    /// candidate window sits by the line being composed.
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let origin = self.last_bounds?.origin;
        let range = self.range_from_utf16(&range);
        let a = self.position(range.start)?;
        let b = self
            .position(range.end)
            .filter(|b| b.y == a.y)
            .unwrap_or(point(a.x, a.y));
        Some(Bounds::from_corners(
            origin + a,
            origin + point(b.x, b.y + self.line_height),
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

/// The runs of `shown`, the composing range underlined.
fn runs_for(
    shown: &str,
    marked: Option<&Range<usize>>,
    font: gpui::Font,
    color: gpui::Hsla,
) -> Vec<TextRun> {
    let run = TextRun {
        len: shown.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    match marked {
        Some(m) => [
            TextRun {
                len: m.start,
                ..run.clone()
            },
            TextRun {
                len: m.end - m.start,
                underline: Some(UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            },
            TextRun {
                len: shown.len() - m.end,
                ..run
            },
        ]
        .into_iter()
        .filter(|r| r.len > 0)
        .collect(),
        None => vec![run],
    }
}

/// Shapes `shown` wrapped at `width`: one line per hard line.
fn shape(
    shown: &str,
    marked: Option<&Range<usize>>,
    color: gpui::Hsla,
    width: Pixels,
    window: &Window,
) -> Vec<WrappedLine> {
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let runs = runs_for(shown, marked, style.font(), color);
    window
        .text_system()
        .shape_text(
            SharedString::from(shown.to_owned()),
            font_size,
            &runs,
            Some(width),
            None,
        )
        .map_or_else(|_| Vec::new(), |lines| lines.into_iter().collect())
}

/// The text, the selection and the caret; it also hands typed text to
/// the field.
struct TextBlock {
    field: Entity<TextArea>,
}

/// What [`TextBlock`] paints.
struct Painted {
    lines: Vec<(Pixels, WrappedLine)>,
    selection: Vec<gpui::PaintQuad>,
    caret: Option<gpui::PaintQuad>,
}

impl Element for TextBlock {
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
        style.min_size.width = px(0.0).into();
        let field = self.field.read(cx);
        let shown = if field.text.is_empty() {
            field.placeholder.to_string()
        } else {
            field.text.clone()
        };
        let line_height = window.line_height();
        let id = window.request_measured_layout(style, move |known, available, window, _| {
            let width = known.width.unwrap_or(match available.width {
                AvailableSpace::Definite(w) => w,
                _ => px(10_000.0),
            });
            let lines = shape(&shown, None, gpui::black(), width, window);
            let height = lines
                .iter()
                .map(|l| l.size(line_height).height)
                .fold(px(0.0), |a, b| a + b)
                .max(line_height);
            size(width, height)
        });
        (id, ())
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
        let line_height = window.line_height();
        let field = self.field.read(cx);
        let empty = field.text.is_empty();
        let shown = if empty {
            field.placeholder.to_string()
        } else {
            field.text.clone()
        };
        let color = if empty { c.text_muted } else { c.text };
        let marked = field.marked.as_ref().filter(|_| !empty);
        let mut top = px(0.0);
        let lines: Vec<(Pixels, WrappedLine)> =
            shape(&shown, marked, color.into(), bounds.size.width, window)
                .into_iter()
                .map(|l| {
                    let at = top;
                    top += l.size(line_height).height;
                    (at, l)
                })
                .collect();
        let at = |i: usize, lines: &[(Pixels, WrappedLine)]| -> Point<Pixels> {
            if empty {
                return point(px(0.0), px(0.0));
            }
            let ix = field.text[..i].matches('\n').count();
            let start = field.text[..i].rfind('\n').map_or(0, |n| n + 1);
            lines
                .get(ix)
                .and_then(|(t, l)| {
                    l.position_for_index(i - start, line_height)
                        .map(|p| point(p.x, *t + p.y))
                })
                .unwrap_or_default()
        };
        let mut selection = Vec::new();
        if !field.selected.is_empty() && !empty {
            // Row by row, from the selection's start to its end.
            let (a, b) = (
                at(field.selected.start, &lines),
                at(field.selected.end, &lines),
            );
            let mut y = a.y;
            while y <= b.y {
                let left = if y == a.y { a.x } else { px(0.0) };
                let right = if y == b.y { b.x } else { bounds.size.width };
                if right > left {
                    selection.push(fill(
                        Bounds::from_corners(
                            bounds.origin + point(left, y),
                            bounds.origin + point(right, y + line_height),
                        ),
                        with_alpha(c.accent, 0.3),
                    ));
                }
                y += line_height;
            }
        }
        let caret_at = at(field.caret(), &lines);
        let caret = field.selected.is_empty().then(|| {
            fill(
                Bounds::new(bounds.origin + caret_at, size(px(1.5), line_height)),
                c.accent,
            )
        });
        // Keep the caret in view of the field's own scroll.
        if field.reveal {
            let view = field.scroll.bounds();
            let offset = field.scroll.offset();
            let caret_top = bounds.top() + caret_at.y;
            let caret_bottom = caret_top + line_height;
            let mut y = offset.y;
            if caret_top < view.top() {
                y += view.top() - caret_top;
            } else if caret_bottom > view.bottom() {
                y -= caret_bottom - view.bottom();
            }
            if y != offset.y {
                field.scroll.set_offset(point(offset.x, y));
                window.refresh();
            }
        }
        Painted {
            lines,
            selection,
            caret,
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
        let line_height = window.line_height();
        for quad in painted.selection.drain(..) {
            window.paint_quad(quad);
        }
        for (top, line) in &painted.lines {
            let _ = line.paint(
                bounds.origin + point(px(0.0), *top),
                line_height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        if focus.is_focused(window)
            && let Some(caret) = painted.caret.take()
        {
            window.paint_quad(caret);
        }
        let lines = std::mem::take(&mut painted.lines);
        self.field.update(cx, |field, _| {
            field.laid = lines;
            field.last_bounds = Some(bounds);
            field.line_height = line_height;
            field.reveal = false;
        });
    }
}

impl Render for TextArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let focused = self.focus.is_focused(window);
        let line_height = theme.text.body * theme.line.base;
        #[allow(clippy::cast_precision_loss)] // A few rows.
        let tall = line_height * self.rows as f32;
        let inner = div()
            .id("text-area-scroll")
            .max_h(tall)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pr(super::scrollbar::LANE)
            .child(TextBlock { field: cx.entity() });
        div()
            .id("text-area")
            .track_focus(&self.focus)
            .key_context("TextArea")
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
            .cursor(CursorStyle::IBeam)
            .w_full()
            .py(theme.spacing.sm)
            .pl(theme.spacing.md)
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(if focused { c.accent } else { c.border_strong })
            .bg(c.background)
            .text_size(theme.text.body)
            .line_height(relative(theme.line.base))
            .child(super::scrollbar::scrollbar(
                "text-area",
                &self.scroll,
                inner,
            ))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    struct Host(Entity<TextArea>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(320.0)).child(self.0.clone())
        }
    }

    fn area(rows: usize, cx: &mut TestAppContext) -> (Entity<TextArea>, &mut VisualTestContext) {
        cx.update(|cx| cx.set_global(Theme::shelf_dark("sans-serif".into())));
        let field = gpui::AppContext::new(cx, |cx| TextArea::new("Notes".into(), 2000, rows, cx));
        let inner = field.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Host(inner));
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        draw(cx);
        (field, cx)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn text(f: &Entity<TextArea>, cx: &mut VisualTestContext) -> String {
        f.read_with(cx, |f, _| f.text().to_owned())
    }

    #[gpui::test]
    fn enter_starts_a_line_and_ctrl_enter_submits(cx: &mut TestAppContext) {
        let (f, cx) = area(8, cx);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&f, move |_, e: &FieldEvent, _| sink.borrow_mut().push(*e))
                .detach();
        });
        cx.simulate_input("one");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("two");
        assert_eq!(text(&f, cx), "one\ntwo");
        cx.simulate_keystrokes("ctrl-enter");
        assert_eq!(seen.borrow().last(), Some(&FieldEvent::Submit));
        assert_eq!(text(&f, cx), "one\ntwo", "no line added");
    }

    #[gpui::test]
    fn up_and_down_keep_the_column(cx: &mut TestAppContext) {
        let (f, cx) = area(8, cx);
        cx.simulate_input("abcdef\nab\nabcdef");
        draw(cx);
        // From the end of the last line up: the short line's end, then
        // back near the same column on the first.
        cx.simulate_keystrokes("up");
        draw(cx);
        assert_eq!(f.read_with(cx, |f, _| f.caret()), 9, "end of \"ab\"");
        cx.simulate_keystrokes("up");
        draw(cx);
        assert_eq!(f.read_with(cx, |f, _| f.caret()), 6, "the first line's end");
        cx.simulate_keystrokes("down down");
        draw(cx);
        assert_eq!(f.read_with(cx, |f, _| f.caret()), 16);
        cx.simulate_keystrokes("ctrl-home");
        assert_eq!(f.read_with(cx, |f, _| f.caret()), 0);
        cx.simulate_keystrokes("end");
        assert_eq!(f.read_with(cx, |f, _| f.caret()), 6);
    }

    #[gpui::test]
    fn a_selection_runs_across_lines(cx: &mut TestAppContext) {
        let (f, cx) = area(8, cx);
        cx.simulate_input("first\nsecond");
        draw(cx);
        cx.simulate_keystrokes("ctrl-home shift-down shift-end");
        draw(cx);
        assert_eq!(f.read_with(cx, |f, _| f.selection()), 0..12);
        cx.simulate_input("x");
        assert_eq!(text(&f, cx), "x");
    }

    #[gpui::test]
    fn long_lines_wrap_and_the_field_scrolls_past_its_rows(cx: &mut TestAppContext) {
        let (f, cx) = area(3, cx);
        cx.simulate_input("one");
        draw(cx);
        let one = f.read_with(cx, |f, _| f.laid.len());
        assert_eq!(one, 1);
        let rows = |f: &Entity<TextArea>, cx: &mut VisualTestContext| {
            f.read_with(cx, |f, _| {
                f.laid
                    .iter()
                    .map(|(_, l)| l.wrap_boundaries().len() + 1)
                    .sum::<usize>()
            })
        };
        cx.simulate_input(&" word".repeat(60));
        draw(cx);
        assert!(rows(&f, cx) > 3, "wrapped: {} rows", rows(&f, cx));
        draw(cx);
        let (view, offset) = f.read_with(cx, |f, _| (f.scroll().bounds(), f.scroll().offset()));
        assert!(view.size.height > px(0.0));
        assert!(offset.y < px(0.0), "scrolled to the caret: {offset:?}");
        let caret = f.read_with(cx, |f, _| f.position(f.caret()).unwrap());
        let block = f.read_with(cx, |f, _| f.last_bounds.unwrap());
        let caret_y = block.top() + caret.y;
        assert!(
            caret_y >= view.top() - px(0.5) && caret_y < view.bottom(),
            "in view"
        );
    }

    #[gpui::test]
    fn pasted_line_breaks_stay_and_controls_go(cx: &mut TestAppContext) {
        let (f, cx) = area(8, cx);
        f.update(cx, |f, cx| f.insert("a\r\nb\u{7}c\rd", cx));
        assert_eq!(text(&f, cx), "a\nbc\nd");
    }

    #[gpui::test]
    fn an_input_methods_bounds_are_on_the_line_composed(cx: &mut TestAppContext) {
        let (f, cx) = area(8, cx);
        cx.simulate_input("first\n");
        draw(cx);
        let bounds = cx.update(|window, cx| {
            f.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "か", None, window, cx);
                f.bounds_for_range(6..7, Bounds::default(), window, cx)
            })
        });
        draw(cx);
        let first = cx.update(|window, cx| {
            f.update(cx, |f, cx| {
                f.bounds_for_range(0..1, Bounds::default(), window, cx)
            })
        });
        let (b, a) = (bounds.unwrap(), first.unwrap());
        assert!(b.top() >= a.bottom() - px(0.5), "{b:?} under {a:?}");
        assert!(f.read_with(cx, |f, _| f.marked.is_some()));
    }
}
