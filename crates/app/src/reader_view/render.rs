// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Drawing the reader in its three presentations.

use fluent_bundle::FluentArgs;
use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, ElementId, Entity, ImageSource,
    InteractiveElement, IntoElement, KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PinchEvent, Render, Rgba, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, img, prelude::FluentBuilder as _, px,
};

use super::{
    CloseReader, Corner, DOCK_STEP, Edge, Extent, FirstPage, Fit, KEY_CONTEXT, LastPage, MiniSize,
    Mode, NextPage, PageError, PageImage, PageState, PanDown, PanUp, Presentation, PreviousPage,
    ReaderView, TURN_SLIDE, ToggleImmersive, TurnLeft, TurnRight, ZoomIn, ZoomOut, ZoomReset,
    bars_animation, clamp_dock, scrub_segments, snap_animation, turn_animation,
};
use crate::{
    i18n::Translate,
    theme::{Colors, Theme},
    ui::{
        ButtonKind, action_button,
        icons::{Icon, icon, icon_button},
        segmented,
    },
};

/// Padding around the mini card's page.
const MINI_PAD: f32 = 10.0;

/// How far into the mini card its resize edges reach.
const MINI_GRIP: f32 = 6.0;

/// The side of the mini card's inner resize corner.
const MINI_CORNER_GRIP: f32 = 16.0;

/// Height of the full and docked readers' top bar.
const TOP_BAR: f32 = 64.0;

/// Height of the full reader's bottom bar, at least.
const BOTTOM_BAR: f32 = 82.0;

/// The narrowest full reader whose top bar fits in one row.
const ONE_ROW_BAR: f32 = 820.0;

/// The narrowest full reader whose page turns carry their labels.
const LABELLED_TURNS: f32 = 560.0;

/// How far the full reader's bars slide as they fade.
const BAR_SLIDE: f32 = 16.0;

/// The narrowest docked reader whose header holds the zoom in its row.
const DOCK_ONE_ROW: f32 = 480.0;

/// Height of the docked reader's footer.
const DOCK_FOOTER: f32 = 56.0;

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
        self.sharpen_later(cx);
        let tracking = self.resizing.is_some()
            || self.drag.is_some()
            || self.pan.is_some()
            || self.mini_resize.is_some();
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
    measure(view, |this, origin, size, cx| {
        let changed = this.stage != size || this.stage_origin != origin;
        if changed {
            this.stage_measured(origin, size, cx);
        }
        changed
    })
}

/// A quiet text button: text on no background until hovered.
fn ghost(
    id: impl Into<ElementId>,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let theme = Theme::get(cx);
    let colors = theme.colors;
    div()
        .id(id.into())
        .flex_none()
        .px(theme.spacing.sm)
        .py(theme.spacing.xs)
        .rounded(theme.radii.sm)
        .text_size(theme.text.small)
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
        .text_color(colors.text_muted)
        .hover(move |style| style.bg(colors.surface_raised).text_color(colors.text))
}

/// `el` at `opacity`, named for tests by the opacity it is drawn at
/// ("mini-controls-0", "mini-controls-1"), so they see what is painted.
fn faded(el: gpui::Div, opacity: f32) -> gpui::Div {
    el.opacity(opacity).debug_selector(move || {
        if opacity > 0.5 {
            "mini-controls-1".into()
        } else {
            "mini-controls-0".into()
        }
    })
}

/// A glass icon button over the mini card's page: 32 px, dense fill.
fn glass_button(
    id: &'static str,
    glyph: Icon,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let c = Theme::get(cx).colors;
    icon_button(id, glyph, label, 32.0, cx)
        .debug_selector(move || id.to_owned())
        .rounded(Theme::get(cx).radii.chip)
        .bg(c.overlay)
        .on_click(on_click)
}

impl ReaderView {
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
            .debug_selector(move || format!("reader-page-{index}"))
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

    /// The current view on its stage: centred where it fits, panned and
    /// scrolled where it is larger.
    fn paged_stage(&mut self, compact: bool, cx: &mut Context<Self>) -> gpui::Div {
        let tall = self.page_overflow() > 0.0;
        let wide = self.overflow_x() > 0.0;
        let boxes = self.view_boxes();
        let content = self.paged_content(&boxes, compact, cx);
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .when(wide, gpui::Styled::justify_start)
            .when(!wide, gpui::Styled::justify_center)
            .when(tall, gpui::Styled::items_start)
            .when(!tall, gpui::Styled::items_center)
            .child(content)
    }

    /// The pages of the current view in `boxes` (reading order), wrapped
    /// in the page-turn animation.
    fn paged_content(
        &mut self,
        boxes: &[Extent],
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = self.visible();
        let states: Vec<_> = view.clone().map(|i| (i, self.drawn(i, cx))).collect();
        let device = self.device_scale;
        let mut pages: Vec<AnyElement> = states
            .into_iter()
            .zip(boxes)
            .map(|((i, state), size)| Self::page_element(i, state, *size, compact, device, cx))
            .collect();
        if self.rtl() {
            pages.reverse();
        }
        let base = -self.pan_left();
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
                        .opacity(0.2 + 0.8 * t)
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
        let stage = self.stage;
        let pan = self.pan_left();
        let device = self.device_scale;
        let mut pages = Vec::with_capacity(visible.len());
        for i in visible {
            let page = self.drawn(i, cx);
            let size = self.strip_box(i);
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
            // On the dock's focused handle the arrows, Home and End
            // resize the dock; the panel sits on the right, so left widens.
            .on_action(cx.listener(|this, _: &TurnLeft, window, cx| {
                if this.dock_handle_focus.is_focused(window) {
                    this.resize_dock_by(DOCK_STEP, cx);
                } else {
                    this.arrow(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TurnRight, window, cx| {
                if this.dock_handle_focus.is_focused(window) {
                    this.resize_dock_by(-DOCK_STEP, cx);
                } else {
                    this.arrow(false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PanUp, _, cx| this.arrow_vertical(false, cx)))
            .on_action(cx.listener(|this, _: &PanDown, _, cx| this.arrow_vertical(true, cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_in(cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_out(cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.reset_zoom(cx)))
            .on_action(cx.listener(|this, _: &NextPage, _, cx| this.page_key(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousPage, _, cx| this.page_key(false, cx)))
            .on_action(cx.listener(|this, _: &FirstPage, window, cx| {
                if this.dock_handle_focus.is_focused(window) {
                    this.resize_dock_by(-f32::INFINITY, cx);
                } else {
                    this.go_to(0, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &LastPage, window, cx| {
                if this.dock_handle_focus.is_focused(window) {
                    this.resize_dock_by(f32::INFINITY, cx);
                } else {
                    let last = this.count().saturating_sub(1);
                    this.go_to(last, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleImmersive, _, cx| {
                // Only the full reader has bars to hide.
                if this.presentation == Presentation::Full {
                    this.toggle_immersive(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseReader, _, cx| {
                // Escape closes an open menu first.
                if this.fit_menu {
                    this.toggle_fit_menu(cx);
                } else if this.size_menu {
                    this.toggle_size_menu(cx);
                } else {
                    this.close(cx);
                }
            }))
    }

    /// Wheel input on the stage.
    /// Wheel and pinch input on the stage: Ctrl with the wheel, or a
    /// pinch, zooms around the pointer.
    fn wheeled(element: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        element
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let delta = event.delta.pixel_delta(window.line_height());
                let notch = !event.delta.precise();
                if event.modifiers.control {
                    let at = (event.position.x.as_f32(), event.position.y.as_f32());
                    this.wheel_zoom(delta.y.as_f32(), notch, at, cx);
                } else {
                    this.wheel(delta.x.as_f32(), delta.y.as_f32(), notch, cx);
                }
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                let at = (event.position.x.as_f32(), event.position.y.as_f32());
                this.zoom_by((1.0 + event.delta).max(0.1), Some(at), cx);
            }))
    }

    /// A press on the page: a double click toggles the zoom, a single one
    /// starts panning a page larger than the stage. Returns whether the
    /// page took the press.
    fn page_pressed(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
        if event.click_count == 2 {
            self.pan = None;
            self.toggle_zoom((x, y), cx);
            return true;
        }
        self.start_pan(x, y);
        cx.notify();
        self.pan.is_some()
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
            self.paged_stage(false, cx).into_any_element()
        };
        // The page area: between the bars, or the whole reader while
        // immersive. Nothing is drawn under a bar laid out beside it.
        let stage = div()
            .id("reader-stage")
            .debug_selector(|| "reader-stage".into())
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.page_pressed(event, cx);
                }),
            )
            .child(measure_stage(view))
            .child(stage);
        let immersive = self.immersive;
        let laid_out = (!immersive).then(|| {
            (
                self.top_bar(cx).into_any_element(),
                self.bottom_bar(cx).into_any_element(),
            )
        });
        let overlay = (immersive && self.bars_drawn()).then(|| {
            let from_top = self.revealed == Edge::Top;
            let bar = if from_top {
                self.top_bar(cx)
            } else {
                self.bottom_bar(cx)
            };
            self.fading_bar(bar, from_top, cx)
        });
        let menu = self.fit_menu.then(|| self.fit_menu(cx));
        let root = div()
            .id("reader-full")
            .size_full()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme.colors.reader)
            .font_family(theme.font_family.clone())
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.pointer_over(event.position.y.as_f32(), cx);
            }))
            .map(|d| match laid_out {
                Some((top, bottom)) => d.child(top).child(stage).child(bottom),
                None => d.child(stage),
            })
            .children(overlay)
            .children(menu);
        let root = self.keyed(div().size_full().child(root), cx);
        Self::wheeled(root, cx).into_any_element()
    }

    fn bar_hover(cx: &mut Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(|this, hovered: &bool, _, cx| {
            this.over_controls = *hovered;
            if *hovered {
                this.idle = None;
            } else {
                this.conceal_later(cx);
            }
        })
    }

    /// The immersive reader's bar over the page, fading and sliding in
    /// from its edge (`from_top`) as it shows, and out as it hides. While
    /// it fades out it no longer takes the pointer.
    fn fading_bar(
        &self,
        bar: gpui::Stateful<gpui::Div>,
        from_top: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = self.controls;
        let bar = bar.absolute().left_0().right_0();
        let bar = if shown {
            bar.occlude().on_hover(Self::bar_hover(cx))
        } else {
            bar
        };
        let place = move |d: gpui::Stateful<gpui::Div>, v: f32| {
            // A short slide: the bar stays under a pointer that comes back
            // to it while it shows.
            let off = px(-BAR_SLIDE * (1.0 - v));
            let d = d.opacity(v);
            if from_top { d.top(off) } else { d.bottom(off) }
        };
        match bars_animation(cx).filter(|_| self.bars_serial > 0) {
            Some(animation) => bar
                .with_animation(
                    (
                        if from_top { "bars-top" } else { "bars-bottom" },
                        self.bars_serial,
                    ),
                    animation,
                    move |d, t| place(d, if shown { t } else { 1.0 - t }),
                )
                .into_any_element(),
            None => place(bar, if shown { 1.0 } else { 0.0 }).into_any_element(),
        }
    }

    /// The title of the book and the chapter, as the bars show them.
    fn title_block(&self, cx: &App) -> gpui::Div {
        let theme = Theme::get(cx);
        let colors = theme.colors;
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .text_size(theme.text.base)
                    .font_weight(theme.weights.bold)
                    .line_height(gpui::relative(theme.line.card))
                    .text_color(colors.text)
                    .truncate()
                    .child(self.book.title.clone()),
            )
            .child(
                div()
                    .text_size(theme.text.small)
                    .text_color(colors.text_muted)
                    .truncate()
                    .child(self.book.chapter_label.clone()),
            )
    }

    /// An icon button of the bars: 44 px with a tooltip.
    fn bar_button(
        id: &'static str,
        glyph: Icon,
        label: SharedString,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let size = Theme::get(cx).layout.control.as_f32();
        icon_button(id, glyph, label, size, cx)
            .debug_selector(move || id.to_owned())
            .on_click(on_click)
    }

    /// Whether the full reader is too narrow for its top bar in one row.
    fn narrow_bar(&self) -> bool {
        self.window_width < ONE_ROW_BAR
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = Theme::get(cx).clone();
        let colors: Colors = theme.colors;
        let modes = [Mode::Single, Mode::Spread, Mode::Webtoon];
        let options = [
            ("reader-mode-single", cx.t("reader-mode-single")),
            ("reader-mode-spread", cx.t("reader-mode-spread")),
            ("reader-mode-webtoon", cx.t("reader-mode-webtoon")),
        ];
        let selected = modes.iter().position(|m| *m == self.mode).unwrap_or(0);
        let view = cx.entity().downgrade();
        let pick = move |ix: usize, cx: &mut App| {
            let _ = view.update(cx, |this, cx| this.set_mode(modes[ix], cx));
        };
        let close = Self::bar_button(
            "close",
            Icon::ChevronLeft,
            cx.t("reader-close"),
            cx,
            cx.listener(|this, _, _, cx| this.close(cx)),
        );
        let view_controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .child(segmented(&options, selected, cx, pick))
            .child(self.zoom_controls(cx));
        let window_controls = self.window_controls(cx);
        let row = || {
            div()
                .w_full()
                .min_h(px(TOP_BAR))
                .flex()
                .items_center()
                .gap(px(10.0))
        };
        let bar = div()
            .id("reader-top")
            .debug_selector(|| "reader-top".into())
            .flex_none()
            .w_full()
            .px(theme.spacing.lg)
            .flex()
            .flex_col()
            .bg(with_alpha(colors.sidebar, 0.92))
            .border_b_1()
            .border_color(colors.border);
        if self.narrow_bar() {
            // Two rows: what the reader is and where it goes, then how the
            // page is shown, wrapping again on the narrowest windows.
            bar.child(
                row()
                    .child(close)
                    .child(self.title_block(cx))
                    .child(window_controls),
            )
            .child(
                div()
                    .w_full()
                    .pb(theme.spacing.sm)
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(view_controls),
            )
        } else {
            bar.child(
                row()
                    .child(close)
                    .child(self.title_block(cx))
                    .child(view_controls)
                    .child(window_controls),
            )
        }
    }

    /// The top bar's buttons for where the reader is: immersive, dock and
    /// mini.
    fn window_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let colors = Theme::get(cx).colors;
        let immersive = self.immersive;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .child(
                Self::bar_button(
                    "immersive",
                    Icon::EyeOff,
                    cx.t(if immersive {
                        "reader-immersive-off"
                    } else {
                        "reader-immersive-on"
                    }),
                    cx,
                    cx.listener(|this, _, _, cx| this.toggle_immersive(cx)),
                )
                .when(immersive, move |d| d.bg(colors.surface_raised)),
            )
            .child(Self::bar_button(
                "dock",
                Icon::Dock,
                cx.t("reader-dock"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Docked, cx)),
            ))
            .child(Self::bar_button(
                "mini",
                Icon::Mini,
                cx.t("reader-mini"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Mini, cx)),
            ))
    }

    /// Zoom out, the zoom in percent (a button that opens the page-fit
    /// menu, where its bounds are kept for the menu to hang from), and
    /// zoom in.
    fn zoom_controls(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let mut args = FluentArgs::new();
        #[expect(clippy::cast_possible_truncation, reason = "within 1 and 100,000")]
        let percent = self.zoom_percent().round().clamp(1.0, 100_000.0) as i64;
        args.set("percent", percent);
        let (low, high) = self.zoom_range();
        let fit = div()
            .id("fit")
            .debug_selector(|| "fit".into())
            .h(theme.layout.control)
            .min_w(px(64.0))
            .px(theme.spacing.sm)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(theme.radii.lg)
            .text_size(theme.text.body)
            .font_weight(theme.weights.semibold)
            .text_color(c.text)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface_raised))
            .when(self.fit_menu, move |d| d.bg(c.surface_raised))
            .tooltip(crate::ui::activity::tooltip(cx.t("reader-fit")))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_fit_menu(cx)))
            .child(cx.t_args("reader-zoom-percent", &args))
            .child({
                let at = std::rc::Rc::clone(&self.fit_button);
                canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| {})
                    .absolute()
                    .inset_0()
            });
        let step = |id: &'static str, glyph, label, enabled: bool, cx: &mut Context<Self>| {
            let zoom_in = id == "zoom-in";
            Self::bar_button(
                id,
                glyph,
                label,
                cx,
                cx.listener(move |this, _, _, cx| {
                    if zoom_in {
                        this.zoom_in(cx);
                    } else {
                        this.zoom_out(cx);
                    }
                }),
            )
            .when(!enabled, |d| d.opacity(0.4))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .child(step(
                "zoom-out",
                Icon::Minus,
                cx.t("reader-zoom-out"),
                self.zoom > low + 1e-4,
                cx,
            ))
            .child(crate::ui::focusable(fit, &theme))
            .child(step(
                "zoom-in",
                Icon::Plus,
                cx.t("reader-zoom-in"),
                self.zoom < high - 1e-4,
                cx,
            ))
    }

    /// The page-fit menu under its button.
    fn fit_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let fits = [
            (Fit::Page, cx.t("reader-fit-page")),
            (Fit::Width, cx.t("reader-fit-width")),
            (Fit::Height, cx.t("reader-fit-height")),
            (Fit::Original, cx.t("reader-fit-original")),
        ];
        let rows = fits
            .into_iter()
            .filter(|(fit, _)| {
                self.paging() != Mode::Webtoon || matches!(fit, Fit::Width | Fit::Original)
            })
            .map(|(fit, label)| {
                let on = self.fit() == fit && (self.zoom - 1.0).abs() < 0.01;
                let el = div()
                    .id(("fit", fit as usize))
                    .debug_selector(move || format!("reader-fit-{}", fit as usize))
                    .h(theme.layout.menu_row)
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .rounded(px(7.0))
                    .text_size(theme.text.body)
                    .text_color(c.text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_raised))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_fit(fit, cx);
                        this.toggle_fit_menu(cx);
                    }))
                    .child(div().flex_1().child(label))
                    .when(on, |d| d.child(icon(Icon::Check, 16.0, c.accent)));
                crate::ui::focusable(el, &theme)
            })
            .collect::<Vec<_>>();
        let menu = div()
            .id("reader-fit-menu")
            .debug_selector(|| "reader-fit-menu".into())
            .w(px(240.0))
            .p(px(6.0))
            .flex()
            .flex_col()
            .rounded(theme.radii.card)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.popover.clone())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                // A press on the fit button is its own: it closes the menu.
                let on_button = this
                    .fit_button
                    .get()
                    .is_some_and(|b| b.contains(&event.position));
                if this.fit_menu && !on_button {
                    this.toggle_fit_menu(cx);
                }
            }))
            .on_hover(Self::bar_hover(cx))
            .children(rows);
        let at = self.fit_button.get().unwrap_or_default();
        gpui::deferred(
            gpui::anchored()
                .anchor(gpui::Anchor::TopRight)
                .attach(at, gpui::Anchor::BottomRight)
                .offset(gpui::point(px(0.0), px(6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(menu),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// The scrubber: one segment per run of pages, laid in reading order,
    /// the read ones in the accent, and one thumb over the segments of the
    /// current view, drawn as a single shape however many pages it holds.
    fn scrubber(&self, cx: &mut Context<Self>) -> gpui::Div {
        let colors = Theme::get(cx).colors;
        let view = self.visible();
        let ranges = scrub_segments(self.count());
        let len = ranges.len();
        let last = len.saturating_sub(1);
        let current: Vec<usize> = ranges
            .iter()
            .enumerate()
            .filter(|(_, pages)| pages.start < view.end && view.start < pages.end)
            .map(|(n, _)| n)
            .collect();
        let segments = ranges
            .into_iter()
            .enumerate()
            .map(|(n, pages)| {
                let read = pages.start < view.end;
                let first = pages.start;
                let (start, end) = if self.rtl() {
                    (n == last, n == 0)
                } else {
                    (n == 0, n == last)
                };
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
                            .h(px(4.0))
                            .when(start, |d| d.rounded_l(px(2.0)))
                            .when(end, |d| d.rounded_r(px(2.0)))
                            .bg(if read {
                                colors.accent
                            } else {
                                colors.border_strong
                            })
                            .hover(move |style| style.bg(colors.text_muted)),
                    )
            })
            .collect::<Vec<_>>();
        // The thumb spans the current segments, from the side reading
        // starts at; it takes no clicks, the segments under it do.
        let thumb = match (current.first(), current.last()) {
            (Some(&from), Some(&to)) if len > 0 => {
                let left = if self.rtl() { len - 1 - to } else { from };
                #[expect(clippy::cast_precision_loss, reason = "at most 120 segments")]
                let (left, width) = (
                    left as f32 / len as f32,
                    (to - from + 1) as f32 / len as f32,
                );
                Some(
                    div()
                        .debug_selector(|| "reader-scrub-thumb".into())
                        .absolute()
                        .top(px(6.0))
                        .h(px(8.0))
                        .left(gpui::relative(left))
                        .w(gpui::relative(width))
                        .rounded(px(4.0))
                        .bg(colors.accent_hover),
                )
            }
            _ => None,
        };
        div()
            .debug_selector(|| "reader-scrub".into())
            .relative()
            .flex()
            .items_center()
            .when(self.rtl(), gpui::Styled::flex_row_reverse)
            .children(segments)
            .children(thumb)
    }

    fn bottom_bar(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = Theme::get(cx).clone();
        let colors = theme.colors;
        let skipped = self.skipped();
        let count = self.count();
        let (first, last) = ("1".to_owned(), count.to_string());
        let (left_end, right_end) = if self.rtl() {
            (last, first)
        } else {
            (first, last)
        };
        let caption = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(theme.spacing.md)
            .text_size(theme.text.small)
            .text_color(colors.text_muted)
            .child(div().flex_none().child(left_end))
            .child(
                div()
                    .debug_selector(|| "reader-page-label".into())
                    .min_w_0()
                    .truncate()
                    .child(self.page_label(cx)),
            )
            .child(div().flex_none().child(right_end));
        // Narrow, the turns are icons: the scrubber keeps its room.
        let narrow = self.window_width < LABELLED_TURNS;
        let turn = |this: &Self, left: bool, cx: &mut Context<Self>| {
            if narrow {
                this.turn_icon(left, cx).into_any_element()
            } else {
                this.turn_button(left, cx).into_any_element()
            }
        };
        div()
            .id("reader-bottom")
            .debug_selector(|| "reader-bottom".into())
            .flex_none()
            .w_full()
            .min_h(px(BOTTOM_BAR))
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .flex()
            .items_center()
            .gap(if narrow {
                theme.spacing.sm
            } else {
                theme.spacing.lg
            })
            .bg(with_alpha(colors.sidebar, 0.92))
            .border_t_1()
            .border_color(colors.border)
            .child(turn(self, true, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .child(self.scrubber(cx))
                    .child(caption)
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
                    }),
            )
            .child(turn(self, false, cx))
    }

    /// The labelled button that turns towards its side: "Next" on the
    /// left of a right-to-left book, "Previous" on its right.
    fn turn_button(&self, left: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let forward = left == self.rtl();
        let label = cx.t(if forward {
            "reader-next"
        } else {
            "reader-previous"
        });
        let glyph = if left {
            Icon::ChevronLeft
        } else {
            Icon::ChevronRight
        };
        let id = if left { "turn-left" } else { "turn-right" };
        let content = div()
            .flex()
            .items_center()
            .gap(theme.spacing.xs)
            .when(left, |d| d.child(icon(glyph, 16.0, theme.colors.text)))
            .child(label)
            .when(!left, |d| d.child(icon(glyph, 16.0, theme.colors.text)));
        action_button(id, content, ButtonKind::Secondary, cx)
            .debug_selector(move || id.to_owned())
            .on_click(cx.listener(move |this, _, _, cx| this.turn_towards(left, cx)))
    }

    /// A small icon button that turns towards its side, for the docked
    /// reader's footer.
    fn turn_icon(&self, left: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let forward = left == self.rtl();
        let label = cx.t(if forward {
            "reader-next"
        } else {
            "reader-previous"
        });
        let glyph = if left {
            Icon::ChevronLeft
        } else {
            Icon::ChevronRight
        };
        let id = if left { "turn-left" } else { "turn-right" };
        icon_button(id, glyph, label, 36.0, cx)
            .debug_selector(move || id.to_owned())
            .on_click(cx.listener(move |this, _, _, cx| this.turn_towards(left, cx)))
    }

    /// The docked reader: the same top bar as the full one with fewer
    /// buttons, the page, and a footer to turn it.
    fn docked_panel(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let colors = theme.colors;
        let one_row = clamp_dock(self.dock_width, self.window_width) >= DOCK_ONE_ROW;
        let zoom = self.zoom_controls(cx);
        let header = div()
            .h(px(TOP_BAR))
            .flex_none()
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .gap(theme.spacing.xs)
            .when(!one_row, |d| d.border_b_1().border_color(colors.border))
            .child(self.title_block(cx).mr(theme.spacing.sm))
            .map(|d| if one_row { d.child(zoom) } else { d })
            .child(Self::bar_button(
                "expand",
                Icon::Maximize,
                cx.t("reader-expand"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Full, cx)),
            ))
            .child(Self::bar_button(
                "mini",
                Icon::Mini,
                cx.t("reader-mini"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Mini, cx)),
            ))
            .child(Self::bar_button(
                "close",
                Icon::Close,
                cx.t("reader-close"),
                cx,
                cx.listener(|this, _, _, cx| this.close(cx)),
            ));
        // Narrow, the zoom gets a row of its own under the title.
        let zoom_row = (!one_row).then(|| {
            div()
                .flex_none()
                .pb(theme.spacing.sm)
                .flex()
                .justify_center()
                .border_b_1()
                .border_color(colors.border)
                .child(self.zoom_controls(cx))
        });
        let header = div()
            .flex_none()
            .flex()
            .flex_col()
            .when(one_row, |d| d.border_b_1().border_color(colors.border))
            .child(header)
            .children(zoom_row);
        let stage = self.compact_stage(px(16.0), false, cx);
        let menu = self.fit_menu.then(|| self.fit_menu(cx));
        let footer = div()
            .h(px(DOCK_FOOTER))
            .flex_none()
            .px(theme.spacing.sm)
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(colors.border)
            .child(self.turn_icon(true, cx))
            .child(
                div()
                    .debug_selector(|| "reader-page-label".into())
                    .text_size(theme.text.small)
                    .text_color(colors.text_muted)
                    .child(self.page_label(cx)),
            )
            .child(self.turn_icon(false, cx));
        self.panel(false, cx)
            .child(header)
            .child(stage)
            .child(footer)
            .children(menu)
    }

    /// The stage of the docked and mini readers: the whole current page,
    /// `pad` in from the edges.
    fn compact_stage(
        &mut self,
        pad: gpui::Pixels,
        mini: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let view = cx.entity();
        let content = self.paged_stage(mini, cx);
        div()
            .id("reader-compact-stage")
            .debug_selector(|| "reader-stage".into())
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    // A zoomed page pans rather than moving the mini card.
                    if this.page_pressed(event, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(pad)
                    .bottom(pad)
                    .left(pad)
                    .right(pad)
                    .child(measure_stage(view))
                    .child(div().absolute().inset_0().child(content)),
            )
    }

    /// The column the docked and mini readers draw in, with their keys,
    /// wheel and focus.
    fn panel(&self, keyed: bool, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx);
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.reader)
            .font_family(theme.font_family.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                }),
            );
        if keyed {
            Self::wheeled(self.keyed(panel, cx), cx)
        } else {
            panel
        }
    }

    /// The dock's left edge, dragged to resize it: a line shows while the
    /// pointer is over it, it is dragged, or it has focus, when the arrow
    /// keys, Home and End resize it ([`Self::keyed`]). A double click puts
    /// the default width back.
    fn dock_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let resizing = self.resizing.is_some();
        div()
            .id("dock-resize")
            .debug_selector(|| "dock-resize".into())
            .role(gpui::Role::Splitter)
            .aria_label(cx.t("reader-dock-resize"))
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-4.0))
            .w(px(8.0))
            .flex()
            .justify_center()
            .cursor_col_resize()
            .track_focus(&self.dock_handle_focus)
            .tab_index(0)
            .group("dock-resize")
            .on_key_up(cx.listener(|this, _: &KeyUpEvent, _, cx| this.keep_dock(cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.dock_handle_focus, cx);
                    if event.click_count == 2 {
                        this.resizing = None;
                        this.reset_dock(cx);
                    } else {
                        this.start_resize(event.position.x.as_f32());
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .debug_selector(|| "dock-resize-line".into())
                    .w(px(2.0))
                    .h_full()
                    .rounded(px(1.0))
                    .when(resizing, |d| d.bg(c.accent))
                    .group_hover("dock-resize", |s| s.bg(c.border_strong)),
            )
            .focus_visible(move |s| s.bg(with_alpha(c.accent, 0.35)))
    }

    fn render_docked(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let panel = self.docked_panel(cx);
        let entrance = (self.presentation_serial > 0)
            .then(|| bars_animation(cx))
            .flatten();
        // The keys hold over the handle too: it takes only its own.
        let body = div()
            .size_full()
            .relative()
            .border_l_1()
            .border_color(theme.colors.border)
            .child(panel)
            .child(self.dock_handle(cx));
        let body = Self::wheeled(self.keyed(body, cx), cx);
        match entrance {
            // Slides in 40 px from the right as it fades in.
            Some(animation) => body
                .with_animation(("dock-in", self.presentation_serial), animation, |d, t| {
                    d.opacity(t).left(px(40.0 * (1.0 - t)))
                })
                .into_any_element(),
            None => body.into_any_element(),
        }
    }

    /// The mini card's footer: turn to the next page, the title and
    /// chapter over a progress bar, and the page.
    fn mini_footer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let view = self.visible();
        let count = self.count();
        #[expect(clippy::cast_precision_loss, reason = "page counts are small")]
        let fraction = if count == 0 {
            0.0
        } else {
            (view.end as f32 / count as f32).clamp(0.0, 1.0)
        };
        let mut args = FluentArgs::new();
        args.set("page", view.start + 1);
        args.set("count", count);
        let next = icon_button(
            "mini-next",
            if self.rtl() {
                Icon::ChevronLeft
            } else {
                Icon::ChevronRight
            },
            cx.t("reader-next-page"),
            36.0,
            cx,
        )
        .debug_selector(|| "mini-next".into())
        .bg(c.surface_raised)
        .on_click(cx.listener(|this, _, _, cx| this.page_key(true, cx)));
        div()
            .h(px(super::MINI_FOOTER))
            .flex_none()
            .px(px(10.0))
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .child(next)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.xs)
                    .child(
                        div()
                            .text_size(theme.text.caption)
                            .font_weight(theme.weights.bold)
                            .text_color(c.text)
                            .truncate()
                            .child(format!("{} · {}", self.book.title, self.book.chapter_label)),
                    )
                    .child(
                        div()
                            .h(px(3.0))
                            .w_full()
                            .rounded(px(2.0))
                            .bg(c.border_strong)
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(fraction))
                                    .rounded(px(2.0))
                                    .bg(c.accent),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(cx.t_args("reader-mini-page", &args)),
            )
    }

    /// The mini card's buttons over its page: full view, dock, close.
    fn mini_controls(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        div()
            .absolute()
            .top(px(6.0))
            .right(px(6.0))
            .flex()
            .gap(theme.spacing.xs)
            .track_focus(&self.mini_controls)
            // Shown under the pointer, and while one of them has focus.
            .map(|d| {
                faded(
                    d,
                    if self.mini_controls_shown(window, cx) || self.size_menu {
                        1.0
                    } else {
                        0.0
                    },
                )
            })
            .group_hover("mini-card", |s| s.opacity(1.0))
            .child(
                glass_button(
                    "mini-size",
                    Icon::Filters,
                    cx.t("reader-size"),
                    cx,
                    cx.listener(|this, _, _, cx| this.toggle_size_menu(cx)),
                )
                .child({
                    let at = std::rc::Rc::clone(&self.size_button);
                    canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| {})
                        .absolute()
                        .inset_0()
                }),
            )
            .child(glass_button(
                "expand",
                Icon::Maximize,
                cx.t("reader-expand"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Full, cx)),
            ))
            .child(glass_button(
                "dock",
                Icon::Dock,
                cx.t("reader-dock"),
                cx,
                cx.listener(|this, _, _, cx| this.set_presentation(Presentation::Docked, cx)),
            ))
            .child(glass_button(
                "close",
                Icon::Close,
                cx.t("reader-close"),
                cx,
                cx.listener(|this, _, _, cx| this.close(cx)),
            ))
    }

    fn render_mini(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let view = cx.entity();
        let measure_area = measure(view.clone(), |this, origin, size, _| {
            let changed = this.mini_area != (origin, size);
            this.mini_area = (origin, size);
            changed
        });
        if self.mini_area.1.w <= 0.0 {
            // Before the area is first laid out its size is unknown (it
            // starts beside the sidebar, not at the window's edge): only
            // measure it, and draw the card in the next frame.
            return div()
                .absolute()
                .inset_0()
                .child(measure_area)
                .into_any_element();
        }
        let area = self.mini_area.1;
        #[cfg(test)]
        self.cards_drawn.push(self.mini_area.1.w > 0.0);
        let target = self.card_origin(area);
        let card_size = self.mini_drawn();
        let stage = self.compact_stage(px(MINI_PAD), true, cx);
        let controls = self.mini_controls(window, cx);
        let footer = self.mini_footer(cx);
        let panel = self
            .panel(true, cx)
            .child(stage.relative().child(controls))
            .child(footer);
        let card = div()
            .id("mini-card")
            .debug_selector(|| "mini-card".into())
            .group("mini-card")
            .absolute()
            .w(px(card_size.w))
            .h(px(card_size.h))
            .rounded(theme.radii.xl)
            .overflow_hidden()
            .border_1()
            .border_color(theme.colors.border_strong)
            .shadow(theme.shadows.hero.clone())
            .occlude()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.start_drag(event.position.x.as_f32(), event.position.y.as_f32());
                    cx.notify();
                }),
            )
            .child(panel)
            .children(self.mini_grips(cx));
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
        let menu = self.size_menu.then(|| self.size_menu(cx));
        div()
            .absolute()
            .inset_0()
            .child(measure_area)
            .child(placed)
            .children(menu)
            .into_any_element()
    }

    /// The mini card's resize grips: the edges and the corner that face
    /// away from the corner it rests in, so that it grows into the window.
    fn mini_grips(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = Theme::get(cx).colors;
        let (top, left) = match self.corner {
            Corner::TopLeft => (true, true),
            Corner::TopRight => (true, false),
            Corner::BottomLeft => (false, true),
            Corner::BottomRight => (false, false),
        };
        // Resting on the left it grows rightwards, at the top downwards.
        let gx = if left { 1.0 } else { -1.0 };
        let gy = if top { 1.0 } else { -1.0 };
        let grip = |id: &'static str, grow: (f32, f32), cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .absolute()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
                        this.start_mini_resize(x, y, grow);
                        cx.notify();
                    }),
                )
                .hover(move |s| s.bg(with_alpha(c.accent, 0.25)))
        };
        let side = grip("mini-resize-x", (gx, 0.0), cx)
            .top_0()
            .bottom_0()
            .w(px(MINI_GRIP))
            .cursor_ew_resize()
            .map(|d| if left { d.right_0() } else { d.left_0() });
        let edge = grip("mini-resize-y", (0.0, gy), cx)
            .left_0()
            .right_0()
            .h(px(MINI_GRIP))
            .cursor_ns_resize()
            .map(|d| if top { d.bottom_0() } else { d.top_0() });
        let corner = grip("mini-resize-corner", (gx, gy), cx)
            .w(px(MINI_CORNER_GRIP))
            .h(px(MINI_CORNER_GRIP))
            .map(|d| if left { d.right_0() } else { d.left_0() })
            .map(|d| if top { d.bottom_0() } else { d.top_0() })
            .map(|d| {
                if top == left {
                    d.cursor_nwse_resize()
                } else {
                    d.cursor_nesw_resize()
                }
            });
        vec![
            side.into_any_element(),
            edge.into_any_element(),
            corner.into_any_element(),
        ]
    }

    /// The mini card's size menu, under its button.
    fn size_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let current = self.mini_size();
        let rows = MiniSize::ALL
            .into_iter()
            .map(|size| {
                let (id, key) = match size {
                    MiniSize::Small => ("mini-size-small", "reader-size-small"),
                    MiniSize::Medium => ("mini-size-medium", "reader-size-medium"),
                    MiniSize::Large => ("mini-size-large", "reader-size-large"),
                };
                let el = div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .h(theme.layout.menu_row)
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .rounded(px(7.0))
                    .text_size(theme.text.body)
                    .text_color(c.text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_raised))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_mini_size(size, cx)))
                    .child(div().flex_1().child(cx.t(key)))
                    .when(current == Some(size), |d| {
                        d.child(icon(Icon::Check, 16.0, c.accent))
                    });
                crate::ui::focusable(el, &theme)
            })
            .collect::<Vec<_>>();
        let menu = div()
            .id("mini-size-menu")
            .debug_selector(|| "mini-size-menu".into())
            .w(px(180.0))
            .p(px(6.0))
            .flex()
            .flex_col()
            .rounded(theme.radii.card)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.popover.clone())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                // A press on the size button is its own: it closes the menu.
                let on_button = this
                    .size_button
                    .get()
                    .is_some_and(|b| b.contains(&event.position));
                if this.size_menu && !on_button {
                    this.toggle_size_menu(cx);
                }
            }))
            .children(rows);
        let at = self.size_button.get().unwrap_or_default();
        gpui::deferred(
            gpui::anchored()
                .anchor(gpui::Anchor::TopRight)
                .attach(at, gpui::Anchor::BottomRight)
                .offset(gpui::point(px(0.0), px(6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(menu),
        )
        .with_priority(1)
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
