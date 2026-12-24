// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Views. The library, work, settings, login and first-run screens follow
//! the approved design; the reader is a placeholder. Shared controls live here, drawn
//! from the theme tokens only.

pub mod activity;
pub mod art_frame;
pub mod conflicts;
pub mod cover;
pub mod cover_row;
pub mod discover;
pub mod downloads;
pub mod entry;
pub mod episode_list;
pub mod episode_rows;
pub mod feeds;
pub mod file_selection;
pub mod find_episodes;
pub mod find_volumes;
pub mod first_run;
pub mod folders;
pub mod home;
pub mod icons;
pub mod input;
pub mod layout;
pub mod library;
pub mod lists;
pub mod login;
pub mod mini_player;
pub mod multi_select;
pub mod now_playing;
pub mod palette;
pub mod reading;
pub mod remote_work;
pub mod root;
pub mod schedule;
pub mod scrollbar;
pub mod select;
pub mod settings;
pub mod sidebar;
pub mod slider;
pub mod text_area;
#[cfg(test)]
mod title_language_tests;
pub mod tracked;
pub mod video_area;
pub mod video_controls;
pub mod work;
pub mod work_details;
pub mod work_header;
pub mod year_picker;

use gpui::{
    App, ClickEvent, Div, ElementId, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, relative,
};
use tracker::ListStatus;

use crate::{i18n::Translate, nav::MediaKind, nav::Route, theme::Theme};

/// Asks the root view to show another screen. Screens emit it; the root
/// subscribes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Navigate(pub Route);

/// Asks the root to open one chapter of a local work in the reader, as a
/// chapter row of the work page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadChapter {
    /// The work.
    pub work: domain::ids::WorkId,
    /// The chapter.
    pub chapter: domain::ids::ChapterId,
}

/// Asks the root to go back one screen, as the back button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Back;

gpui::actions!(
    focus,
    [
        /// Move keyboard focus to the next control.
        FocusNext,
        /// Move keyboard focus to the previous control.
        FocusPrevious,
    ]
);

/// Tab and shift-tab walk the controls made with [`focusable`].
#[must_use]
pub fn focus_key_bindings() -> Vec<gpui::KeyBinding> {
    vec![
        gpui::KeyBinding::new("tab", FocusNext, None),
        gpui::KeyBinding::new("shift-tab", FocusPrevious, None),
    ]
}

/// Handles [`FocusNext`] and [`FocusPrevious`] on `root`, the window's
/// top element, so they work whatever has focus, or nothing. While a modal
/// holds focus ([`hold_focus`]), they cycle through its controls only.
///
/// All of the app's Tab handling is here and in [`hold_focus`] /
/// [`focus_trap`].
pub fn with_focus_keys<E: InteractiveElement>(root: E) -> E {
    root.on_action(|_: &FocusNext, window, cx| step_focus(true, window, cx))
        .on_action(|_: &FocusPrevious, window, cx| step_focus(false, window, cx))
}

/// Closes a control's menu when focus leaves the control: `handles` are
/// where its focus may be, the trigger and any field in its menu. Tab
/// moves focus through the window root's binding ([`with_focus_keys`])
/// before the control sees the key, so this is what closes a menu on
/// Tab, as on any other move of focus away. Made on the control's first
/// render, where the window is at hand; keep the subscriptions.
pub fn close_on_focus_out<T: 'static>(
    handles: &[FocusHandle],
    window: &mut Window,
    cx: &mut gpui::Context<T>,
    close: fn(&mut T, &mut gpui::Context<T>),
) -> Vec<gpui::Subscription> {
    handles
        .iter()
        .map(|handle| {
            let all = handles.to_vec();
            cx.on_focus_out(handle, window, move |this, _, window, cx| {
                if !all.iter().any(|h| h.contains_focused(window, cx)) {
                    close(this, cx);
                }
            })
        })
        .collect()
}

/// The modals open now, the latest last: each is the focus handle its
/// container tracks with [`focus_trap`].
#[derive(Default)]
struct Modals(Vec<FocusHandle>);

impl gpui::Global for Modals {}

/// Keeps Tab inside the modal `view` while it lives: `trap` is the handle
/// its container tracks with [`focus_trap`]. Call it when the modal is
/// made; it lets go when the view is dropped.
pub fn hold_focus<V: 'static>(trap: &FocusHandle, cx: &mut gpui::Context<V>) {
    cx.default_global::<Modals>().0.push(trap.clone());
    let id = trap.clone();
    cx.on_release(move |_, cx| {
        cx.default_global::<Modals>().0.retain(|h| *h != id);
    })
    .detach();
}

/// Whether a modal was drawn in the frame before this one: what a modal
/// in a cached page, whose drawing is reused, still says.
pub(crate) fn modal_rendered(window: &Window, cx: &App) -> bool {
    cx.try_global::<Modals>()
        .is_some_and(|m| m.0.iter().any(|h| h.is_rendered(window)))
}

/// How many modals hold focus now, for tests.
#[cfg(test)]
pub(crate) fn open_modals(cx: &App) -> usize {
    cx.try_global::<Modals>().map_or(0, |m| m.0.len())
}

/// The container of a modal: it tracks `trap` (see [`hold_focus`]), and a
/// press on its background does not take focus from its controls.
#[must_use]
pub fn focus_trap(el: Stateful<Div>, trap: &FocusHandle) -> Stateful<Div> {
    // A modal's backdrop covers the window: the mini player's video goes
    // while one is drawn.
    el.child(mini_player::over_video_whole_window())
        .track_focus(trap)
        .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
}

/// Moves focus to the next or previous control, within the latest modal
/// if one is open.
fn step_focus(forward: bool, window: &mut Window, cx: &mut App) {
    let step = |window: &mut Window, cx: &mut App| {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
    };
    // The latest modal drawn: one alive but not shown (a one-click Play's
    // dialogs while they pick on their own) has nothing to walk, and
    // would take focus where nothing is drawn.
    let trap = cx
        .try_global::<Modals>()
        .and_then(|m| m.0.iter().rev().find(|h| h.is_rendered(window)).cloned());
    let Some(trap) = trap else {
        step(window, cx);
        return;
    };
    // Walk the window's tab order until it comes back inside the modal;
    // bounded, in case the modal has no control at all.
    for _ in 0..512 {
        step(window, cx);
        if trap.contains_focused(window, cx) && !trap.is_focused(window) {
            return;
        }
    }
    window.focus(&trap, cx);
}

/// The window's top element: the background, the base text style (15 px
/// on 1.5 lines, as the prototype's body) and the focus keys.
pub fn window_root<E: InteractiveElement + Styled>(root: E, theme: &Theme) -> E {
    with_focus_keys(root)
        .bg(theme.colors.background)
        .text_color(theme.colors.text)
        .font_family(theme.font_family.clone())
        .text_size(theme.text.base)
        .line_height(relative(theme.line.base))
}

/// How loud a button is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The main action: accent fill.
    Primary,
    /// A secondary action: an outline.
    Secondary,
    /// A quiet action: no outline until hovered.
    Ghost,
}

/// How far the focus ring reaches outside its element: a row that clips
/// its children leaves this much room around them.
pub const FOCUS_RING: gpui::Pixels = gpui::px(2.0);

/// The focus ring: a 2 px accent outline around the element, for the
/// prototype's `:focus-visible`. Drawn as a hard shadow, so it follows the
/// corner radius. The prototype leaves a 2 px gap that shows what is
/// behind; a shadow cannot be clear, and a gap in any one colour shows as
/// a band on every other surface, so the ring sits on the edge. Shown for
/// keyboard focus only.
#[must_use]
pub fn focus_ring(theme: &Theme) -> Vec<gpui::BoxShadow> {
    vec![gpui::BoxShadow {
        color: theme.colors.accent.into(),
        offset: gpui::point(gpui::px(0.0), gpui::px(0.0)),
        blur_radius: gpui::px(0.0),
        spread_radius: FOCUS_RING,
        inset: false,
    }]
}

/// Makes `el` reachable with Tab, pressable with Enter and Space, and
/// ringed while it has keyboard focus.
#[must_use]
pub fn focusable(el: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
    let ring = focus_ring(theme);
    el.tab_index(0).focus_visible(move |s| s.shadow(ring))
}

/// A button of `kind` with `label`; add `on_click` (and an icon child)
/// to it. 44 px tall, as every control in the prototype.
pub fn action_button(
    id: impl Into<ElementId>,
    label: impl IntoElement,
    kind: ButtonKind,
    cx: &App,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let base = div()
        .id(id.into())
        .h(theme.layout.control)
        .flex_none()
        .px(theme.spacing.lg)
        .flex()
        .items_center()
        .justify_center()
        .gap(theme.spacing.sm)
        .rounded(theme.radii.lg)
        .border_1()
        .text_size(theme.text.body)
        .line_height(relative(theme.line.control))
        .whitespace_nowrap()
        .cursor_pointer();
    let styled = match kind {
        ButtonKind::Primary => base
            .bg(c.accent)
            .border_color(c.accent)
            .text_color(c.on_accent)
            .font_weight(theme.weights.strong)
            .hover(move |s| s.bg(c.accent_hover).border_color(c.accent_hover))
            .active(move |s| s.opacity(0.85)),
        ButtonKind::Secondary => base
            .border_color(c.border_strong)
            .text_color(c.text)
            .hover(move |s| s.bg(c.surface_raised))
            .active(move |s| s.bg(c.border_strong)),
        ButtonKind::Ghost => base
            .border_color(gpui::transparent_black())
            .text_color(c.text_sub)
            .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
            .active(move |s| s.bg(c.border_strong)),
    };
    focusable(styled, theme).child(label)
}

/// A small button for rows and toolbars: 36 px, chip radius. `selected`
/// fills it with the accent, for a choice that is on.
pub fn button(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let el = div()
        .id(id.into())
        .h(gpui::px(36.0))
        .px(theme.spacing.md)
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme.radii.chip)
        .border_1()
        .text_size(theme.text.caption)
        .line_height(relative(theme.line.control))
        .whitespace_nowrap()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(c.accent)
                .border_color(c.accent)
                .text_color(c.on_accent)
                .font_weight(theme.weights.semibold)
        })
        .when(!selected, move |d| {
            d.border_color(c.border_strong)
                .text_color(c.text)
                .hover(move |s| s.bg(c.surface_raised))
                .active(move |s| s.bg(c.border_strong))
        })
        .on_click(on_click);
    focusable(el, theme).child(label)
}

/// A screen heading: 30 px, weight 800, tight lines, in the display cut.
pub fn headline(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .font_family(theme.display_family.clone())
        .text_size(theme.text.headline)
        .font_weight(theme.weights.heavy)
        .line_height(relative(theme.line.tight))
        .text_color(theme.colors.text)
        .child(text)
}

/// A section heading: 17 px, weight 650.
pub fn section_title(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.title)
        .font_weight(theme.weights.strong)
        .line_height(relative(theme.line.tight))
        .text_color(theme.colors.text)
        .child(text)
}

/// Secondary text.
pub fn muted(text: SharedString, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.small)
        .line_height(relative(theme.line.base))
        .text_color(theme.colors.text_muted)
        .child(text)
}

/// Body text that explains: 13 px muted on 1.5 lines, as the
/// prototype's notes and setting hints. [`muted`] is the 12 px caption.
pub fn hint(text: SharedString, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .text_size(theme.text.caption)
        .line_height(relative(theme.line.base))
        .text_color(theme.colors.text_muted)
        .child(text)
}

/// The panel an empty, failed or not-yet state shows in, as the
/// prototype's: a surface with 40 px of padding, an optional icon, a
/// 17 px bold title and a muted line, all centred. Add actions as
/// children; `selector` names it for tests.
pub fn state_panel(
    selector: &'static str,
    icon: Option<icons::Icon>,
    title: SharedString,
    detail: Option<SharedString>,
    cx: &App,
) -> Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .debug_selector(move || selector.to_owned())
        .w_full()
        .p(gpui::px(40.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(theme.spacing.sm)
        .rounded(theme.radii.xl)
        .bg(c.surface)
        .text_center()
        .when_some(icon, |d, i| {
            d.child(
                div()
                    .pb(theme.spacing.xs)
                    .child(icons::icon(i, 28.0, c.text_muted)),
            )
        })
        .child(
            div()
                .text_size(theme.text.title)
                .font_weight(theme.weights.bold)
                .line_height(relative(theme.line.card))
                .text_color(c.text)
                .child(title),
        )
        .when_some(detail, |d, detail| {
            d.child(
                div()
                    .max_w(gpui::px(460.0))
                    .text_size(theme.text.body)
                    .line_height(relative(theme.line.base))
                    .text_color(c.text_muted)
                    .child(detail),
            )
        })
}

/// `button` as a screen reader names it: a button called `label`, its
/// visible words.
fn named_button(button: Stateful<Div>, label: SharedString) -> Stateful<Div> {
    button.role(gpui::Role::Button).aria_label(label)
}

/// The main action of a screen or dialog.
pub fn primary_button(
    id: &'static str,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    named_button(
        action_button(id, label.clone(), ButtonKind::Primary, cx),
        label,
    )
    .debug_selector(|| id.to_owned())
    .on_click(on_click)
}

/// A secondary action: the outlined button ([`ButtonKind::Secondary`]).
pub fn ghost_button(
    id: &'static str,
    label: SharedString,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    named_button(
        action_button(id, label.clone(), ButtonKind::Secondary, cx),
        label,
    )
    .debug_selector(|| id.to_owned())
    .on_click(on_click)
}

/// A filter chip: 34 px, radius 8, 13 px text.
pub fn chip(
    id: &'static str,
    label: SharedString,
    on: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    chip_with(id, id.to_owned(), label, on, cx).on_click(on_click)
}

/// A chip with any element id, for chips made in a loop; `selector` names
/// it for tests. Add `on_click` to it.
pub fn chip_with(
    id: impl Into<ElementId>,
    selector: String,
    label: SharedString,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let el = div()
        .id(id.into())
        .debug_selector(move || selector.clone())
        .h(theme.layout.chip)
        .px(theme.spacing.md)
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme.radii.chip)
        .border_1()
        .border_color(c.border_strong)
        .text_size(theme.text.caption)
        .line_height(relative(theme.line.control))
        .whitespace_nowrap()
        .when(on, |d| d.bg(c.border_strong).text_color(c.text))
        .when(!on, move |d| {
            d.text_color(c.text_sub)
                .hover(move |s| s.bg(c.surface_raised))
                .active(move |s| s.bg(c.border_strong))
        })
        .cursor_pointer();
    focusable(el, theme).child(label)
}

/// The anime / manga badge.
pub fn kind_badge(tab: MediaKind, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    let (fg, bg, id) = match tab {
        MediaKind::Anime => (theme.colors.anime.0, theme.colors.anime.1, "kind-anime"),
        MediaKind::Manga => (theme.colors.manga.0, theme.colors.manga.1, "kind-manga"),
    };
    div()
        .flex_none()
        .px(gpui::px(7.0))
        .py(theme.spacing.xxs)
        .rounded(theme.radii.sm)
        .bg(bg)
        .text_color(fg)
        .text_size(theme.text.micro)
        .line_height(relative(theme.line.control))
        .font_weight(theme.weights.bold)
        .child(cx.t(id))
}

/// Where a status badge sits, which decides its fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeOn {
    /// Over artwork: dense dark glass.
    Art,
    /// On a surface: the status colour, faint, over the surface.
    Surface,
}

/// An 8 px dot in the colour of `status`, as the prototype puts before a
/// title. Pair it with the label somewhere: colour alone is not enough.
pub fn status_dot(status: ListStatus, cx: &App) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .flex_none()
        .size(gpui::px(8.0))
        .rounded_full()
        .bg(theme.colors.status.of(status))
}

/// The list status of a work: a dot and the status's name for `tab`
/// ("Watching", "Reading", "Planning"...), both in the status's colour.
pub fn status_badge(status: ListStatus, tab: MediaKind, on: BadgeOn, cx: &App) -> Div {
    let theme = Theme::get(cx);
    let fg = theme.colors.status.of(status);
    let bg = match on {
        BadgeOn::Art => theme.colors.overlay_strong,
        BadgeOn::Surface => crate::theme::solid_badge_fill(fg, theme.colors.surface),
    };
    div()
        .flex_none()
        .h(gpui::px(24.0))
        .px(theme.spacing.sm)
        .flex()
        .items_center()
        .gap(gpui::px(6.0))
        .rounded(theme.radii.pill)
        .bg(bg)
        .text_color(fg)
        .text_size(theme.text.small)
        .line_height(relative(theme.line.control))
        .font_weight(theme.weights.bold)
        .whitespace_nowrap()
        .child(div().flex_none().size(gpui::px(7.0)).rounded_full().bg(fg))
        .child(library::status_label(status, tab, cx))
}

/// A small chip of text over artwork, such as a rank or a score: 24 px
/// dark glass, as the prototype's `.badge`.
pub fn overlay_badge(text: SharedString, color: gpui::Rgba, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .flex_none()
        .h(gpui::px(24.0))
        .px(theme.spacing.sm)
        .flex()
        .items_center()
        .rounded(theme.radii.pill)
        .bg(theme.colors.overlay)
        .text_color(color)
        .text_size(theme.text.small)
        .line_height(relative(theme.line.control))
        .font_weight(theme.weights.bold)
        .whitespace_nowrap()
        .child(text)
}

/// A segmented control: one segment per option, the selected one filled.
/// Each option is an element id (also its test selector) and a label;
/// `on_pick` gets the index picked.
pub fn segmented(
    options: &[(&'static str, SharedString)],
    selected: usize,
    cx: &App,
    on_pick: impl Fn(usize, &mut App) + Clone + 'static,
) -> Div {
    segmented_gated(options, selected, |_| true, cx, on_pick)
}

/// [`segmented`] where only the options `usable` says yes to can be
/// picked: the others show at half strength, with no hover, no click
/// and no tab stop.
pub fn segmented_gated(
    options: &[(&'static str, SharedString)],
    selected: usize,
    usable: impl Fn(usize) -> bool,
    cx: &App,
    on_pick: impl Fn(usize, &mut App) + Clone + 'static,
) -> Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    div()
        .flex()
        .flex_none()
        .gap(gpui::px(3.0))
        .p(theme.spacing.xs)
        .rounded(theme.radii.lg)
        .bg(c.surface)
        .children(options.iter().enumerate().map(|(ix, (id, label))| {
            let on = ix == selected;
            let pick = on_pick.clone();
            let id = *id;
            let el = div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .h(theme.layout.chip)
                .px(gpui::px(15.0))
                .flex()
                .items_center()
                .rounded(gpui::px(7.0))
                .text_size(theme.text.caption)
                .line_height(relative(theme.line.control))
                .font_weight(theme.weights.semibold)
                .whitespace_nowrap()
                .when(on, |d| d.bg(c.border_strong).text_color(c.text));
            if !usable(ix) {
                return el
                    .when(!on, |d| d.text_color(c.text_muted))
                    .opacity(0.5)
                    .child(label.clone());
            }
            let el = el
                .when(!on, move |d| {
                    d.text_color(c.text_muted)
                        .hover(move |s| s.text_color(c.text))
                })
                .cursor_pointer()
                .on_click(move |_, _, cx| pick(ix, cx));
            focusable(el, theme).child(label.clone())
        }))
}

/// The media switch: one tab per [`MediaKind::ALL`], anime first.
pub fn media_switch(
    current: MediaKind,
    cx: &App,
    on_pick: impl Fn(MediaKind, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let options: Vec<_> = MediaKind::ALL
        .iter()
        .map(|tab| match tab {
            MediaKind::Anime => ("media-anime", cx.t("media-anime")),
            MediaKind::Manga => ("media-manga", cx.t("media-manga")),
        })
        .collect();
    let selected = MediaKind::ALL
        .iter()
        .position(|t| *t == current)
        .unwrap_or(0);
    segmented(&options, selected, cx, move |ix, cx| {
        on_pick(MediaKind::ALL[ix], cx);
    })
}

/// A window root with a control outside a modal, as the app's root around
/// a dialog, for focus tests.
#[cfg(test)]
pub(crate) mod testing {
    use gpui::{AnyView, Context, FocusHandle, IntoElement, ParentElement, Render, Window, px};

    use super::{InteractiveElement as _, Styled as _, chip, div, window_root, with_focus_keys};
    use crate::theme::Theme;

    /// A control under the app's window root, with its Tab handling,
    /// between two chips to Tab to: the focus keys must be bound. A field
    /// in a menu is drawn last, so Tab from it wraps to the first chip.
    pub(crate) struct Rooted {
        pub(crate) focus: FocusHandle,
        pub(crate) control: AnyView,
    }

    impl Render for Rooted {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::get(cx).clone();
            window_root(div().track_focus(&self.focus), &theme)
                .size_full()
                .p(px(20.0))
                .flex()
                .gap(px(8.0))
                .items_start()
                .child(chip("before", "Before".into(), false, cx, |_, _, _| {}))
                .child(div().w(px(200.0)).child(self.control.clone()))
                .child(chip("after", "After".into(), false, cx, |_, _, _| {}))
        }
    }

    pub(crate) struct Host {
        pub(crate) focus: FocusHandle,
        pub(crate) modal: AnyView,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            with_focus_keys(div().track_focus(&self.focus))
                .size_full()
                .child(chip("outside", "Outside".into(), false, cx, |_, _, _| {}))
                .child(self.modal.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{
        Context, KeyUpEvent, Keystroke, Render, TestAppContext, VisualTestContext, px, size,
    };

    use super::*;

    struct Two {
        clicks: Rc<RefCell<Vec<&'static str>>>,
        focus: gpui::FocusHandle,
    }

    impl Render for Two {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (a, b) = (self.clicks.clone(), self.clicks.clone());
            // As the app's root: it holds focus when no control does.
            with_focus_keys(div().track_focus(&self.focus))
                .size_full()
                .flex()
                .gap(px(8.0))
                .child(chip("one", "One".into(), false, cx, move |_, _, _| {
                    a.borrow_mut().push("one");
                }))
                .child(primary_button("two", "Two".into(), cx, move |_, _, _| {
                    b.borrow_mut().push("two");
                }))
        }
    }

    fn press_enter(cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        });
    }

    #[gpui::test]
    fn tab_walks_the_controls_and_enter_presses_them(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(focus_key_bindings()));
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let shared = clicks.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Two {
                clicks: shared,
                focus,
            }
        });
        cx.simulate_resize(size(px(600.0), px(200.0)));
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        cx.simulate_keystrokes("shift-tab");
        press_enter(cx);
        assert_eq!(*clicks.borrow(), ["one", "two", "one"]);
    }

    /// [`Two`] with a modal that holds focus but is not drawn, as a
    /// one-click Play's dialogs while they pick on their own.
    struct HiddenModal {
        two: Two,
        _trap: gpui::FocusHandle,
    }

    impl Render for HiddenModal {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let (a, b) = (self.two.clicks.clone(), self.two.clicks.clone());
            with_focus_keys(div().track_focus(&self.two.focus))
                .size_full()
                .flex()
                .gap(px(8.0))
                .child(chip("one", "One".into(), false, cx, move |_, _, _| {
                    a.borrow_mut().push("one");
                }))
                .child(primary_button("two", "Two".into(), cx, move |_, _, _| {
                    b.borrow_mut().push("two");
                }))
        }
    }

    #[gpui::test]
    fn a_modal_not_drawn_does_not_hold_tab(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(focus_key_bindings()));
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let shared = clicks.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let trap = cx.focus_handle();
            hold_focus(&trap, cx);
            HiddenModal {
                two: Two {
                    clicks: shared,
                    focus,
                },
                _trap: trap,
            }
        });
        cx.simulate_resize(size(px(600.0), px(200.0)));
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        press_enter(cx);
        assert_eq!(*clicks.borrow(), ["one"]);
    }
}
