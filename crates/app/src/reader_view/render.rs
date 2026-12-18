// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Drawing the reader in its three presentations.

use fluent_bundle::FluentArgs;
use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, ElementId, Entity, ImageSource,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Render, Rgba, ScrollEvent, SharedString, StatefulInteractiveElement, Styled,
    Window, canvas, div, img, prelude::FluentBuilder as _, px,
};
use reader::Direction;

use super::{
    CloseReader, Extent, FirstPage, Fit, KEY_CONTEXT, LastPage, Mode, NextPage, PageError,
    PageImage, PageState, Presentation, PreviousPage, ReaderView, TURN_SLIDE, TurnLeft, TurnRight,
    clamp_dock, contain, page_box, scrub_segments, snap_animation, turn_animation,
};
use crate::{
    i18n::Translate,
    theme::{Colors, Theme},
};

/// The mini reader's card.
pub const MINI_CARD: Extent = Extent::new(240.0, 384.0);

/// Height of the docked and mini readers' header and footer rows.
const ROW: f32 = 40.0;

/// `color` at `alpha` opacity: bars over the page are translucent.
fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

impl Render for ReaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.stats.0 += 1;
        }
        let viewport = window.viewport_size();
        self.window_width = viewport.width.as_f32();
        self.device_scale = window.scale_factor();
        let body = match self.presentation {
            Presentation::Full => self.render_full(window, cx),
            Presentation::Docked => self.render_docked(cx),
            Presentation::Mini => self.render_mini(window, cx),
        };
        self.load_missing(cx);
        let tracking = self.resizing.is_some() || self.drag.is_some() || self.pan.is_some();
        let view = cx.entity();
        let dock = clamp_dock(self.dock_width, self.window_width);
        div()
            .size_full()
            .when(self.presentation == Presentation::Docked, |this| {
                this.w(px(dock))
                    .flex_none()
                    .debug_selector(|| "reader-dock".into())
            })
            .when(self.presentation == Presentation::Mini, |this| {
                this.absolute().inset_0()
            })
            .child(body)
            .when(tracking, |this| this.child(pointer_tracker(view)))
    }
}

/// Follows the pointer over the whole window while a resize or drag runs,
/// wherever the pointer goes.
fn pointer_tracker(view: Entity<ReaderView>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            let moved = view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Bubble {
                    let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
                    moved.update(cx, |this, cx| this.pointer_moved(x, y, cx));
                }
            });
            let released = view;
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == gpui::DispatchPhase::Bubble {
                    released.update(cx, ReaderView::pointer_released);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Records the size its parent laid out at, for the next frame.
fn measure(
    view: Entity<ReaderView>,
    record: impl Fn(&mut ReaderView, (f32, f32), Extent, &mut Context<ReaderView>) -> bool + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, _, cx| {
            let origin = (bounds.origin.x.as_f32(), bounds.origin.y.as_f32());
            let size = Extent::new(bounds.size.width.as_f32(), bounds.size.height.as_f32());
            cx.defer(move |cx| {
                view.update(cx, |this, cx| {
                    if record(this, origin, size, cx) {
                        cx.notify();
                    }
                });
            });
        },
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Records the stage size.
fn measure_stage(view: Entity<ReaderView>) -> impl IntoElement {
    measure(view, |this, _, size, cx| {
        let changed = this.stage != size;
        this.stage = size;
        if changed {
            this.clamp_scroll();
            this.check_finished(cx);
        }
        changed
    })
}

/// A quiet button: text on no background until hovered.
fn ghost(
    id: impl Into<ElementId>,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    button(id, label, false, cx, on_click)
}

/// One option of a segmented control.
fn segment(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    button(id, label, selected, cx, on_click)
}

/// A ghost button, or an accent one when `selected`.
fn button(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let theme = Theme::get(cx);
    let colors = theme.colors;
    let base = div()
        .id(id.into())
        .flex_none()
        .px(theme.spacing.sm)
        .py(theme.spacing.xs)
        .rounded(theme.radii.sm)
        .text_size(theme.text.small)
        .cursor_pointer()
        .on_click(on_click)
        .child(label);
    if selected {
        base.bg(colors.accent).text_color(colors.on_accent)
    } else {
        base.text_color(colors.text_muted)
            .hover(move |style| style.bg(colors.surface_hover).text_color(colors.text))
    }
}

/// A row of segments on a shared track.
fn segmented(children: Vec<AnyElement>, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .flex()
        .flex_none()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(theme.radii.md)
        .bg(theme.colors.surface)
        .border_1()
        .border_color(theme.colors.border)
        .children(children)
}

impl ReaderView {
    fn rtl(&self) -> bool {
        self.direction == Direction::RightToLeft
    }

    /// "3 / 24", or "2–3 / 24" for a spread.
    fn page_label(&self, cx: &App) -> SharedString {
        let view = self.visible();
        let mut args = FluentArgs::new();
        args.set("count", self.count());
        if view.len() > 1 {
            args.set("first", view.start + 1);
            args.set("last", view.end);
            cx.t_args("reader-pages-of", &args)
        } else {
            args.set("page", view.start + 1);
            cx.t_args("reader-page-of", &args)
        }
    }

    /// The page `index` drawn at `size`: the image, a loading box, or the
    /// error in its place.
    fn page_element(
        index: usize,
        state: PageState,
        size: Extent,
        compact: bool,
        device: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let frame = div()
            .id(("page", index))
            .flex_none()
            .w(px(size.w))
            .h(px(size.h));
        match state {
            PageState::Ready(image) => frame
                .relative()
                .children(tiles(index, image, size, device))
                .into_any_element(),
            PageState::Loading => frame
                .bg(theme.colors.placeholder)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(theme.colors.text_muted)
                        .child(cx.t("reader-loading")),
                )
                .into_any_element(),
            PageState::Failed(err) => {
                let mut args = FluentArgs::new();
                args.set("number", index + 1);
                let reason = match err {
                    PageError::Missing => cx.t("reader-error-missing"),
                    PageError::TooLarge => cx.t("reader-error-too-large"),
                    PageError::Unsupported => cx.t("reader-error-unsupported"),
                    PageError::Damaged => cx.t("reader-error-damaged"),
                    PageError::Unreadable => cx.t("reader-error-unreadable"),
                };
                frame
                    .bg(theme.colors.surface)
                    .border_1()
                    .border_color(theme.colors.border_strong)
                    .rounded(theme.radii.md)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(theme.spacing.sm)
                    .p(theme.spacing.lg)
                    .child(
                        div()
                            .text_size(if compact {
                                theme.text.body
                            } else {
                                theme.text.title
                            })
                            .text_color(theme.colors.text)
                            .text_center()
                            .child(cx.t_args("reader-error-title", &args)),
                    )
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .text_color(theme.colors.text_muted)
                            .text_center()
                            .child(reason),
                    )
                    .when(!compact, |this| {
                        this.child(
                            div()
                                .text_size(theme.text.small)
                                .text_color(theme.colors.text_muted)
                                .text_center()
                                .child(cx.t("reader-error-hint")),
                        )
                    })
                    .child(
                        ghost(
                            ("retry", index),
                            cx.t("reader-retry"),
                            cx,
                            cx.listener(move |this, _, _, cx| this.retry(index, cx)),
                        )
                        .border_1()
                        .border_color(theme.colors.border_strong)
                        .text_color(theme.colors.accent),
                    )
                    .into_any_element()
            }
        }
    }

    /// The pages of the current view, laid out by `boxes` and wrapped in
    /// the page-turn animation.
    fn paged_content(
        &mut self,
        boxes: impl Fn(&Self, usize, Extent) -> Extent,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.visible();
        let states: Vec<_> = view.clone().map(|i| (i, self.drawn(i, cx))).collect();
        let device = self.device_scale;
        let mut pages: Vec<AnyElement> = states
            .into_iter()
            .map(|(i, state)| {
                let size = boxes(self, view.len(), self.size_of(i));
                Self::page_element(i, state, size, compact, device, cx)
            })
            .collect();
        if self.rtl() {
            pages.reverse();
        }
        let base = -self.pan_x;
        let content = div()
            .relative()
            .flex()
            .flex_none()
            .top(px(-self.page_scroll))
            .debug_selector(|| "reader-pages".into())
            .children(pages);
        let (direction, serial) = self.turn;
        let reading = if self.rtl() { -1.0 } else { 1.0 };
        let from = TURN_SLIDE * f32::from(direction) * reading;
        match turn_animation(cx) {
            Some(animation) => content
                .with_animation(("turn", serial), animation, move |this, t| {
                    this.left(px(base + from * (1.0 - t)))
                        .opacity(0.4 + 0.6 * t)
                })
                .into_any_element(),
            None => content.left(px(base)).into_any_element(),
        }
    }

    /// The vertical strip: only the pages in and near the viewport are
    /// drawn, each where the strip's layout puts it.
    fn strip(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let strip = self.strip_layout();
        let view = self.stage.h;
        let now = cx.background_executor().now();
        let lag = self.lag_at(now);
        if lag == 0.0 {
            self.lag = None;
        } else {
            window.request_animation_frame();
        }
        let shown = strip.offset_of(self.anchor, view) + lag;
        // Half a screen above and below is drawn too, for the wheel.
        let visible = strip.visible((shown - view / 2.0).max(0.0), view * 2.0);
        self.strip_visible = visible.clone();
        #[cfg(test)]
        {
            self.stats.1 = visible.len();
        }
        self.release_unheld(cx);
        let fit = self.strip_fit();
        let stage = self.stage;
        let pan = self.pan_x;
        let device = self.device_scale;
        let mut pages = Vec::with_capacity(visible.len());
        for i in visible {
            let page = self.drawn(i, cx);
            let size = page_box(fit, stage, 1, self.size_of(i));
            let left = if size.w > stage.w {
                -pan
            } else {
                (stage.w - size.w) / 2.0
            };
            pages.push(
                div()
                    .absolute()
                    .top(px(strip.top(i) - shown))
                    .left(px(left))
                    .child(Self::page_element(i, page, size, false, device, cx)),
            );
        }
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .children(pages)
            .into_any_element()
    }

    /// Keyboard handling shared by every presentation.
    fn keyed(&self, element: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        element
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TurnLeft, _, cx| this.turn_towards(true, cx)))
            .on_action(cx.listener(|this, _: &TurnRight, _, cx| this.turn_towards(false, cx)))
            .on_action(cx.listener(|this, _: &NextPage, _, cx| this.page_key(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousPage, _, cx| this.page_key(false, cx)))
            .on_action(cx.listener(|this, _: &FirstPage, _, cx| this.go_to(0, cx)))
            .on_action(cx.listener(|this, _: &LastPage, _, cx| {
                let last = this.count().saturating_sub(1);
                this.go_to(last, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseReader, _, cx| this.close(cx)))
    }

    /// Wheel input on the stage.
    fn wheeled(element: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        element.on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
            let delta = event.delta.pixel_delta(window.line_height());
            this.wheel(
                delta.x.as_f32(),
                delta.y.as_f32(),
                !event.delta.precise(),
                cx,
            );
        }))
    }

    fn render_full(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let view = cx.entity();
        let stage = if self.count() == 0 {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.colors.text_muted)
                .child(cx.t("reader-empty"))
                .into_any_element()
        } else if self.mode == Mode::Webtoon {
            self.strip(window, cx)
        } else {
            let fit = self.fit;
            let tall = self.page_overflow() > 0.0;
            let wide = self.overflow_x() > 0.0;
            let content = self.paged_content(
                move |this, columns, image| page_box(fit, this.stage, columns, image),
                false,
                cx,
            );
            div()
                .size_full()
                .overflow_hidden()
                .flex()
                .when(wide, gpui::Styled::justify_start)
                .when(!wide, gpui::Styled::justify_center)
                .when(tall, gpui::Styled::items_start)
                .when(!tall, gpui::Styled::items_center)
                .child(content)
                .into_any_element()
        };
        let root = div()
            .id("reader-full")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(theme.colors.background)
            .font_family(theme.font_family.clone())
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| this.show_controls(cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.start_pan(event.position.x.as_f32(), event.position.y.as_f32());
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(measure_stage(view))
                    .child(stage),
            )
            .when(self.controls, |this| {
                this.child(self.top_bar(cx)).child(self.bottom_bar(cx))
            });
        let root = self.keyed(div().size_full().child(root), cx);
        Self::wheeled(root, cx).into_any_element()
    }

    fn bar_hover(cx: &mut Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(|this, hovered: &bool, _, cx| {
            this.over_controls = *hovered;
            if !*hovered {
                this.show_controls(cx);
            }
        })
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let colors: Colors = theme.colors;
        let modes = [
            (Mode::Single, cx.t("reader-mode-single")),
            (Mode::Spread, cx.t("reader-mode-spread")),
            (Mode::Webtoon, cx.t("reader-mode-webtoon")),
        ]
        .into_iter()
        .map(|(mode, label)| {
            segment(
                ("mode", mode as usize),
                label,
                self.mode == mode,
                cx,
                cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)),
            )
            .into_any_element()
        })
        .collect();
        let fits = [
            (Fit::Width, cx.t("reader-fit-width")),
            (Fit::Height, cx.t("reader-fit-height")),
            (Fit::Original, cx.t("reader-fit-original")),
        ]
        .into_iter()
        .filter(|(fit, _)| self.mode != Mode::Webtoon || *fit != Fit::Height)
        .map(|(fit, label)| {
            segment(
                ("fit", fit as usize),
                label,
                self.fit == fit,
                cx,
                cx.listener(move |this, _, _, cx| this.set_fit(fit, cx)),
            )
            .into_any_element()
        })
        .collect();
        div()
            .id("reader-top")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(52.0))
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .bg(with_alpha(colors.background, 0.92))
            .border_b_1()
            .border_color(colors.border)
            .occlude()
            .on_hover(Self::bar_hover(cx))
            .child(ghost(
                "close",
                cx.t("reader-close"),
                cx,
                cx.listener(|this, _, _, cx| this.close(cx)),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme.text.body)
                            .text_color(colors.text)
                            .truncate()
                            .child(self.book.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .text_color(colors.accent)
                            .truncate()
                            .child(self.book.chapter_label.clone()),
                    ),
            )
            .child(segmented(modes, cx))
            .child(segmented(fits, cx))
            .child(ghost(
                "dock",
                cx.t("reader-dock"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Docked, cx)),
            ))
            .child(ghost(
                "mini",
                cx.t("reader-mini"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Mini, cx)),
            ))
    }

    fn bottom_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let colors = theme.colors;
        let view = self.visible();
        let segments = scrub_segments(self.count())
            .into_iter()
            .enumerate()
            .map(|(n, pages)| {
                let shown = pages.start < view.end;
                let current = pages.start < view.end && view.start < pages.end;
                let first = pages.start;
                div()
                    .id(("scrub", n))
                    .flex_1()
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.go_to(first, cx)))
                    .child(
                        div()
                            .w_full()
                            .h(if current { px(6.0) } else { px(4.0) })
                            .bg(if shown {
                                colors.accent
                            } else {
                                colors.border_strong
                            })
                            .hover(move |style| style.bg(colors.text_muted)),
                    )
            })
            .collect::<Vec<_>>();
        let skipped = self.skipped();
        div()
            .id("reader-bottom")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .flex()
            .flex_col()
            .gap(theme.spacing.xs)
            .bg(with_alpha(colors.background, 0.92))
            .border_t_1()
            .border_color(colors.border)
            .occlude()
            .on_hover(Self::bar_hover(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(Self::turn_button(true, cx))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap(px(1.0))
                            .when(self.rtl(), gpui::Styled::flex_row_reverse)
                            .children(segments),
                    )
                    .child(Self::turn_button(false, cx))
                    .child(
                        div()
                            .flex_none()
                            .min_w(px(72.0))
                            .text_size(theme.text.small)
                            .text_color(colors.text)
                            .child(self.page_label(cx)),
                    ),
            )
            .when(skipped > 0, |this| {
                let mut args = FluentArgs::new();
                args.set("count", skipped);
                this.child(
                    div()
                        .debug_selector(|| "reader-skipped".into())
                        .text_size(theme.text.small)
                        .text_color(colors.text_muted)
                        .child(cx.t_args("reader-skipped", &args)),
                )
            })
    }

    /// A ‹ or › button that turns towards its side.
    fn turn_button(left: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if left {
            cx.t("reader-left-glyph")
        } else {
            cx.t("reader-right-glyph")
        };
        let id = if left { "turn-left" } else { "turn-right" };
        ghost(
            id,
            label,
            cx,
            cx.listener(move |this, _, _, cx| this.turn_towards(left, cx)),
        )
        .text_size(Theme::get(cx).text.title)
    }

    /// The docked and mini readers' title row and buttons.
    fn compact_header(&self, mini: bool, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let colors = theme.colors;
        div()
            .h(px(ROW))
            .flex_none()
            .px(theme.spacing.sm)
            .flex()
            .items_center()
            .gap(theme.spacing.xs)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .text_color(colors.text)
                            .truncate()
                            .child(self.book.title.clone()),
                    )
                    .when(!mini, |this| {
                        this.child(
                            div()
                                .text_size(theme.text.small)
                                .text_color(colors.accent)
                                .truncate()
                                .child(self.book.chapter_label.clone()),
                        )
                    }),
            )
            .child(ghost(
                "expand",
                cx.t("reader-expand"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Full, cx)),
            ))
            .when(!mini, |this| {
                this.child(ghost(
                    "mini",
                    cx.t("reader-mini"),
                    cx,
                    cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Mini, cx)),
                ))
            })
            .when(mini, |this| {
                this.child(ghost(
                    "dock",
                    cx.t("reader-dock"),
                    cx,
                    cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Docked, cx)),
                ))
            })
            .child(ghost(
                "close",
                cx.t("reader-close-glyph"),
                cx,
                cx.listener(|this, _, _, cx| this.close(cx)),
            ))
    }

    /// The header and footer the docked and mini readers share, around a
    /// stage that shows the whole current page.
    fn compact(&mut self, mini: bool, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let colors = theme.colors;
        let view = cx.entity();
        let content = self.paged_content(|this, _, image| contain(this.stage, image), mini, cx);
        let header = self.compact_header(mini, cx);
        let stage = div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(colors.background)
            .child(measure_stage(view))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(content),
            );
        let footer = div()
            .h(px(ROW))
            .flex_none()
            .px(theme.spacing.sm)
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(colors.border)
            .child(Self::turn_button(true, cx))
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(colors.text_muted)
                    .child(self.page_label(cx)),
            )
            .child(Self::turn_button(false, cx));
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.surface)
            .font_family(theme.font_family.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                }),
            )
            .child(header)
            .child(stage)
            .child(footer);
        Self::wheeled(self.keyed(panel, cx), cx)
    }

    fn render_docked(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let panel = self.compact(false, cx);
        let resizing = self.resizing.is_some();
        div()
            .size_full()
            .relative()
            .border_l_1()
            .border_color(theme.colors.border_strong)
            .child(panel)
            .child(
                div()
                    .id("dock-resize")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-3.0))
                    .w(px(6.0))
                    .cursor_col_resize()
                    .when(resizing, |this| this.bg(theme.colors.accent))
                    .hover(|style| style.bg(theme.colors.border_strong))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.start_resize(event.position.x.as_f32());
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_mini(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let view = cx.entity();
        let area = if self.mini_area.1.w > 0.0 {
            self.mini_area.1
        } else {
            // Before the first layout: the window, which the next frame
            // corrects if the area is smaller.
            let size = window.viewport_size();
            Extent::new(size.width.as_f32(), size.height.as_f32())
        };
        let target = self.card_origin(area);
        let panel = self.compact(true, cx);
        let card = div()
            .id("mini-card")
            .debug_selector(|| "mini-card".into())
            .absolute()
            .w(px(MINI_CARD.w))
            .h(px(MINI_CARD.h))
            .rounded(theme.radii.lg)
            .overflow_hidden()
            .border_1()
            .border_color(theme.colors.border_strong)
            .shadow_lg()
            .occlude()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.start_drag(event.position.x.as_f32(), event.position.y.as_f32());
                    cx.notify();
                }),
            )
            .child(panel);
        let dragging = self.drag.is_some_and(|drag| drag.moved);
        let placed = match (self.snap, snap_animation(cx)) {
            (Some((from, serial)), Some(animation)) if !dragging => card
                .with_animation(("snap", serial), animation, move |this, t| {
                    this.left(px(from.0 + (target.0 - from.0) * t))
                        .top(px(from.1 + (target.1 - from.1) * t))
                })
                .into_any_element(),
            _ => card.left(px(target.0)).top(px(target.1)).into_any_element(),
        };
        div()
            .absolute()
            .inset_0()
            .child(measure(view, |this, origin, size, _| {
                let changed = this.mini_area != (origin, size);
                this.mini_area = (origin, size);
                changed
            }))
            .child(placed)
            .into_any_element()
    }
}

/// The tiles of page `index` stacked to fill `size`, their edges on whole
/// device pixels so that no seam shows between them.
fn tiles(index: usize, image: PageImage, size: Extent, device: f32) -> Vec<AnyElement> {
    let scale = if image.size.h > 0.0 {
        size.h / image.size.h
    } else {
        0.0
    };
    let heights: Vec<f32> = image
        .tiles
        .iter()
        .map(|tile| super::pages::size_of(tile).h)
        .collect();
    let edges = super::pages::tile_edges(&heights, scale, device);
    image
        .tiles
        .into_iter()
        .enumerate()
        .map(|(k, tile)| {
            let (top, bottom) = (edges[k], edges[k + 1]);
            div()
                .absolute()
                .left_0()
                .top(px(top))
                .w(px(size.w))
                .h(px(bottom - top))
                .debug_selector(move || format!("reader-tile-{index}-{k}"))
                .child(img(ImageSource::Render(tile)).size_full())
                .into_any_element()
        })
        .collect()
}
