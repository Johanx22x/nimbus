// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The line after a removal: "“Title” was removed from your lists." and
//! Undo, for as long as the removal can still be taken back. The removal
//! itself waits in the services as long; this only offers the way back.
//!
//! Undo takes focus when the line appears, and Escape dismisses it.

use std::time::Duration;

use gpui::{
    Context, EventEmitter, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use tracker::sync::WorkKey as RemoteKey;

use crate::{
    i18n::Translate as _,
    theme::Theme,
    ui::icons::{Icon, icon},
};

/// What the undo line tells its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoEvent {
    /// Take the removal of this work back.
    Undo(RemoteKey),
    /// The window ended, or Undo was used: close the line.
    Gone,
}

/// The undo line of one removal.
pub struct UndoBar {
    key: RemoteKey,
    text: SharedString,
    used: bool,
    focus: FocusHandle,
    _timer: Task<()>,
}

impl EventEmitter<UndoEvent> for UndoBar {}

impl UndoBar {
    /// The line for the removal of `key`, shown with `text`, gone after
    /// `window`.
    pub fn new(
        key: RemoteKey,
        text: SharedString,
        window: Duration,
        cx: &mut Context<Self>,
    ) -> Self {
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(window).await;
            let _ = this.update(cx, UndoBar::close);
        });
        Self {
            key,
            text,
            used: false,
            focus: cx.focus_handle().tab_stop(true),
            _timer: timer,
        }
    }

    /// The work removed.
    #[must_use]
    pub fn key(&self) -> RemoteKey {
        self.key
    }

    /// Moves focus to Undo.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    /// Whether Undo has focus.
    #[must_use]
    pub fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Closes the line, leaving the removal to go.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.close(cx);
    }

    /// Takes the removal back, once.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.used {
            return;
        }
        self.used = true;
        cx.emit(UndoEvent::Undo(self.key));
        cx.emit(UndoEvent::Gone);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !self.used {
            self.used = true;
            cx.emit(UndoEvent::Gone);
        }
    }
}

impl Render for UndoBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let ring = crate::ui::focus_ring(&theme);
        let undo = div()
            .id("entry-undo")
            .debug_selector(|| "entry-undo".into())
            .track_focus(&self.focus)
            .focus_visible(move |s| s.shadow(ring))
            .h(px(32.0))
            .px(theme.spacing.md)
            .flex()
            .flex_none()
            .items_center()
            .gap(theme.spacing.xs)
            .rounded(theme.radii.lg)
            .text_size(theme.text.body)
            .font_weight(theme.weights.bold)
            .text_color(c.accent)
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface))
            .on_click(cx.listener(|this, _, _, cx| this.undo(cx)))
            .child(icon(Icon::Undo, 15.0, c.accent))
            .child(cx.t("entry-undo"));
        div()
            .id("entry-undo-bar")
            .debug_selector(|| "entry-undo-bar".into())
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    this.dismiss(cx);
                    cx.stop_propagation();
                }
            }))
            .occlude()
            .max_w(px(560.0))
            .min_w_0()
            .pl(theme.spacing.lg)
            .pr(theme.spacing.sm)
            .py(theme.spacing.sm)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .rounded(theme.radii.xl)
            .border_1()
            .border_color(c.border_strong)
            .bg(c.surface_raised)
            .shadow(theme.shadows.popover.clone())
            .text_size(theme.text.body)
            .text_color(c.text)
            .child(div().flex_1().min_w_0().truncate().child(self.text.clone()))
            .child(undo)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};
    use tracker::{MediaKind, RemoteId};

    use super::*;
    use crate::services::entry::UNDO_WINDOW;

    fn key() -> RemoteKey {
        RemoteKey {
            kind: MediaKind::Anime,
            id: RemoteId(1),
        }
    }

    fn bar(
        cx: &mut TestAppContext,
    ) -> (
        Entity<UndoBar>,
        Rc<RefCell<Vec<UndoEvent>>>,
        &mut VisualTestContext,
    ) {
        crate::ui::library::tests::init(cx);
        let (bar, cx) = cx.add_window_view(|_, cx| {
            UndoBar::new(key(), "“Lantern Road” was removed".into(), UNDO_WINDOW, cx)
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&bar, move |_, e: &UndoEvent, _| sink.borrow_mut().push(*e))
                .detach();
        });
        cx.run_until_parked();
        (bar, seen, cx)
    }

    #[gpui::test]
    fn undo_within_the_window_takes_the_removal_back(cx: &mut TestAppContext) {
        let (_, seen, cx) = bar(cx);
        cx.executor().advance_clock(Duration::from_secs(9));
        cx.run_until_parked();
        assert!(seen.borrow().is_empty(), "still open");
        let at = cx.debug_bounds("entry-undo").expect("Undo").center();
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(*seen.borrow(), [UndoEvent::Undo(key()), UndoEvent::Gone]);
        // The window ending later changes nothing more.
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(seen.borrow().len(), 2);
    }

    #[gpui::test]
    fn after_the_window_the_line_goes_without_undoing(cx: &mut TestAppContext) {
        let (bar, seen, cx) = bar(cx);
        cx.executor().advance_clock(UNDO_WINDOW);
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), [UndoEvent::Gone]);
        bar.update(cx, UndoBar::undo);
        assert_eq!(*seen.borrow(), [UndoEvent::Gone], "too late to undo");
    }

    struct Host(Entity<UndoBar>, gpui::FocusHandle);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::ui::with_focus_keys(div())
                .track_focus(&self.1)
                .size_full()
                .child(self.0.clone())
        }
    }

    #[gpui::test]
    fn undo_works_from_the_keyboard(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        let bar = cx.new(|cx| UndoBar::new(key(), "Removed".into(), UNDO_WINDOW, cx));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&bar, move |_, e: &UndoEvent, _| sink.borrow_mut().push(*e))
                .detach();
        });
        let host = bar.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Host(host, focus)
        });
        cx.run_until_parked();
        cx.update(|window, cx| bar.update(cx, |b, cx| b.focus(window, cx)));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| bar.read(cx).focused(window)));
        cx.simulate_keystrokes("space");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        assert_eq!(seen.borrow().first(), Some(&UndoEvent::Undo(key())));
    }

    #[gpui::test]
    fn escape_dismisses_the_line_without_undoing(cx: &mut TestAppContext) {
        let (bar, seen, cx) = bar(cx);
        cx.update(|window, cx| bar.update(cx, |b, cx| b.focus(window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert_eq!(*seen.borrow(), [UndoEvent::Gone]);
    }
}
