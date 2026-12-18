// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A single-line text field: typed characters, backspace, paste with
//! ctrl-v, enter to submit and escape to cancel. The caret stays at the
//! end. Input methods (IME composition) are not handled yet; that needs
//! GPUI's input handler. A masked field, for pasted sign-in codes, shows
//! dots and wipes its text when cleared.

use gpui::{
    ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, SharedString, Styled, Window, div,
};

use crate::theme::Theme;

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

/// The field.
pub struct TextField {
    text: String,
    placeholder: SharedString,
    max_chars: usize,
    masked: bool,
    focus: FocusHandle,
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
            text: String::new(),
            placeholder,
            max_chars,
            masked: false,
            focus: cx.focus_handle(),
        }
    }

    /// Shows dots instead of the text, for secrets.
    #[must_use]
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// What the field draws: the placeholder, the text, or dots.
    #[must_use]
    pub fn shown(&self) -> SharedString {
        if self.text.is_empty() {
            self.placeholder.clone()
        } else if self.masked {
            SharedString::from("•".repeat(self.text.chars().count().min(32)))
        } else {
            SharedString::from(self.text.clone())
        }
    }

    /// Empties the field, wiping the old text from memory.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if !self.text.is_empty() {
            zeroize::Zeroize::zeroize(&mut self.text);
            cx.emit(FieldEvent::Changed);
            cx.notify();
        }
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Adds `s` at the end, without line breaks or control characters,
    /// up to the limit.
    pub fn insert(&mut self, s: &str, cx: &mut Context<Self>) {
        let room = self.max_chars.saturating_sub(self.text.chars().count());
        let clean: String = s.chars().filter(|c| !c.is_control()).take(room).collect();
        if !clean.is_empty() {
            self.text.push_str(&clean);
            cx.emit(FieldEvent::Changed);
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = k.modifiers;
        match k.key.as_str() {
            "enter" => cx.emit(FieldEvent::Submit),
            "escape" => cx.emit(FieldEvent::Cancel),
            "backspace" => {
                if self.text.pop().is_some() {
                    cx.emit(FieldEvent::Changed);
                    cx.notify();
                }
            }
            "v" if m.control || m.platform => {
                if let Some(text) = cx
                    .read_from_clipboard()
                    .as_ref()
                    .and_then(ClipboardItem::text)
                {
                    self.insert(&text, cx);
                }
            }
            _ if !m.control && !m.alt && !m.platform => {
                if let Some(ch) = k.key_char.clone() {
                    self.insert(&ch, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let focused = self.focus.is_focused(window);
        let empty = self.text.is_empty();
        div()
            .id("text-field")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e, _, cx| this.key_down(e, cx)))
            .h(theme.layout.control)
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(if focused { c.accent } else { c.border_strong })
            .bg(c.background)
            .text_size(theme.text.body)
            .text_color(if empty { c.text_muted } else { c.text })
            .cursor_text()
            .child(self.shown())
            .when(focused, |d| {
                d.child(
                    div()
                        .w(gpui::px(1.5))
                        .h(gpui::px(18.0))
                        .ml(gpui::px(1.0))
                        .bg(c.accent),
                )
            })
    }
}

use gpui::prelude::FluentBuilder as _;

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn typing_backspace_and_the_limit(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::shelf_dark("sans-serif".into())));
        let (field, cx) = cx.add_window_view(|_, cx| TextField::new("Name".into(), 5, cx));
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.simulate_input("Shelf A");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "Shelf"));
        cx.simulate_keystrokes("backspace backspace");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "She"));
    }

    #[gpui::test]
    fn a_masked_field_never_draws_its_text_and_clears(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::shelf_dark("sans-serif".into())));
        let (field, cx) =
            cx.add_window_view(|_, cx| TextField::new("Code".into(), 64, cx).masked());
        cx.update(|window, cx| window.focus(&field.read(cx).focus_handle(cx), cx));
        cx.simulate_input("secret-code");
        field.read_with(cx, |f, _| assert_eq!(f.text(), "secret-code"));
        field.read_with(cx, |f, _| {
            assert!(f.shown().chars().all(|c| c == '•'), "{}", f.shown());
        });
        field.update(cx, super::TextField::clear);
        field.read_with(cx, |f, _| assert_eq!(f.text(), ""));
    }
}
