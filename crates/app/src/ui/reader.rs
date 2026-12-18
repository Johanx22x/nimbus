// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reader screen (placeholder): a vertical strip of blank pages in a plain
//! scrolling `div`, the other container kind smooth scrolling must handle.
//! The reader crate's pages will arrive as bytes through the image cache.

use fluent_bundle::FluentArgs;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement,
    Styled, Window, div, px,
};

use super::muted;
use crate::{
    i18n::Translate,
    nav::WorkKey,
    scroll::{SmoothScrollHandle, smooth_scroll},
    theme::Theme,
};

const PAGES: usize = 24;
const PAGE: (f32, f32) = (560.0, 800.0);

/// The reader screen.
pub struct ReaderView {
    work: WorkKey,
    scroll: SmoothScrollHandle,
}

impl ReaderView {
    /// A reader with nothing open.
    #[must_use]
    pub fn new() -> Self {
        Self {
            work: WorkKey(0),
            scroll: SmoothScrollHandle::new(),
        }
    }

    /// Opens `work`, from the first page when it is another work.
    pub fn open(&mut self, work: WorkKey, cx: &mut Context<Self>) {
        if self.work != work {
            self.work = work;
            self.scroll.handle().set_offset(gpui::Point::default());
        }
        cx.notify();
    }
}

impl Default for ReaderView {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for ReaderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let mut title = FluentArgs::new();
        title.set("number", self.work.0);
        let pages = (1..=PAGES).map(|n| {
            let mut args = FluentArgs::new();
            args.set("number", n);
            div()
                .w(px(PAGE.0))
                .h(px(PAGE.1))
                .flex_none()
                .rounded(theme.radii.sm)
                .bg(theme.colors.surface)
                .flex()
                .items_center()
                .justify_center()
                .child(muted(cx.t_args("reader-page", &args), cx))
        });
        let strip = div()
            .id("reader-strip")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            .items_center()
            .gap(theme.spacing.lg)
            .py(theme.spacing.lg)
            .children(pages);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(theme.spacing.lg)
                    .py(theme.spacing.sm)
                    .child(muted(cx.t_args("reader-title", &title), cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(smooth_scroll(&self.scroll, strip)),
            )
    }
}
