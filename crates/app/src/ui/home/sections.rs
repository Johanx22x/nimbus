// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Home's "Airing" row and its two in-progress grids, as arrangement A
//! draws them: covers with the next episode and a countdown over them,
//! then "Anime in progress" and "Manga in progress" side by side as dense
//! grids of two rows, one above the other in a narrow window.

use std::time::SystemTime;

use domain::entry::EntryChange;

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, relative,
};
use jiff::tz::TimeZone;
use tracker::sync::WorkKey as RemoteKey;

use super::{HeaderLink, HomeView, clock, shade, weekday};
use crate::{
    i18n::Translate,
    nav::{MediaKind, Route},
    services::{
        Services,
        home::{self, AiringCard, ProgressCard, When},
    },
    theme::Theme,
    ui::{
        Navigate, cover, cover_row,
        icons::{Icon, icon},
        overlay_badge,
    },
};

/// An "Airing" cover's width, and in a narrow column.
const AIRING_W: Pixels = px(140.0);
const AIRING_W_NARROW: Pixels = px(128.0);
/// Below this content width the "Airing" covers are the narrow ones.
const AIRING_NARROW_BELOW: Pixels = px(1000.0);
/// Space between "Airing" covers.
const AIRING_GAP: Pixels = px(16.0);

/// Columns of an in-progress grid; it holds two rows of them.
pub(super) const GRID_COLS: usize = 6;
/// Space between in-progress cards across, and between their rows.
const GRID_GAP_X: Pixels = px(10.0);
const GRID_GAP_Y: Pixels = px(14.0);
/// Space between the two in-progress grids side by side.
const PAIR_GAP: Pixels = px(40.0);
/// The narrowest an in-progress card gets beside the other grid.
const GRID_MIN: Pixels = px(84.0);

/// What the "+1" on an in-progress card can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlusOne {
    /// One more episode or chapter can be marked.
    Ready,
    /// The progress is at the work's known length.
    Done,
}

/// The progress one "+1" on a card showing `shown` sets: one past the
/// larger of the card's count and the entry's, queued edits included.
/// A linked work's card can show chapters read here that the tracker
/// has not had yet; counting from the entry alone would lower it.
fn next_progress(services: &Services, key: RemoteKey, shown: u32) -> Option<u32> {
    let view = services.entry_view(key)?;
    Some(view.values.progress.max(shown).saturating_add(1))
}

/// The "+1" of `key`'s card, showing `shown`: `None` when its entry
/// cannot be edited now (signed out, not listed, hidden, a removal
/// queued, no tracker).
pub(super) fn plus_one(services: &Services, key: RemoteKey, shown: u32) -> Option<PlusOne> {
    services.can_edit(key).ok()?;
    let view = services.entry_view(key)?;
    let next = EntryChange::Progress(next_progress(services, key, shown)?);
    Some(
        if domain::entry::check(&next, view.facts, &view.lists, view.format).is_ok() {
            PlusOne::Ready
        } else {
            PlusOne::Done
        },
    )
}

/// Marks one more episode or chapter of `key`, whose card showed
/// `shown`: one edit, shown at once. A second click before the first is
/// sent counts on from it. A refusal at once leaves the card as it was;
/// a later one rolls the entry back in the services.
fn add_one(services: &mut Services, key: RemoteKey, shown: u32, cx: &mut Context<Services>) {
    let Some(next) = next_progress(services, key, shown) else {
        return;
    };
    let _ = services.edit_entry(key, &EntryChange::Progress(next), cx);
}

/// Whether the two in-progress grids fit side by side in `width`: six
/// cards of 84 px each. Narrower, they stack.
#[must_use]
pub fn pair_fits(width: Pixels) -> bool {
    #[allow(clippy::cast_precision_loss)] // Six columns.
    let one = GRID_MIN * GRID_COLS as f32 + GRID_GAP_X * (GRID_COLS as f32 - 1.0);
    width >= one * 2.0 + PAIR_GAP
}

/// The card width of a grid of [`GRID_COLS`] across `width`.
fn grid_card(width: Pixels) -> Pixels {
    #[allow(clippy::cast_precision_loss)] // Six columns.
    let n = GRID_COLS as f32;
    ((width - GRID_GAP_X * (n - 1.0)) / n).max(px(0.0))
}

/// A count of minutes, rounded up, as hours and minutes.
fn minutes_up(d: std::time::Duration) -> u64 {
    d.as_secs().div_ceil(60)
}

/// What an "Airing" card says of when its episode airs ("in 2h 10m",
/// "Tomorrow 17:30", "Sat 22:30", "Aired 20 min ago").
pub(super) fn when_text(when: When, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    match when {
        When::In(left) => {
            let m = minutes_up(left).max(1);
            if m < 60 {
                args.set("minutes", m);
                cx.t_args("home-airing-in-minutes", &args)
            } else {
                args.set("hours", m / 60);
                args.set("minutes", format!("{:02}", m % 60));
                cx.t_args("home-airing-in-hours", &args)
            }
        }
        When::Ago(ago) => {
            let m = (ago.as_secs() / 60).max(1);
            if m < 60 {
                args.set("minutes", m);
                cx.t_args("home-airing-ago-minutes", &args)
            } else {
                args.set("hours", m / 60);
                cx.t_args("home-airing-ago-hours", &args)
            }
        }
        When::Tomorrow(at) => {
            args.set("time", clock(at));
            cx.t_args("home-airing-tomorrow", &args)
        }
        When::Day(day, at) => {
            args.set("day", weekday(day, cx).to_string());
            args.set("time", clock(at));
            cx.t_args("home-airing-day", &args)
        }
    }
}

/// A thin bar `fraction` full along the bottom of a cover, inset so it
/// stays inside the cover's rounded corners.
fn cover_bar(fraction: f32, theme: &Theme) -> gpui::Div {
    let c = theme.colors;
    div()
        .absolute()
        .left(px(5.0))
        .right(px(5.0))
        .bottom(px(4.0))
        .h(px(3.0))
        .rounded(theme.radii.pill)
        .bg(gpui::rgba(0x0000_0080))
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0.0, 1.0)))
                .rounded(theme.radii.pill)
                .bg(c.accent),
        )
}

impl HomeView {
    /// "Airing": one row of the shows being watched that are still
    /// airing, soonest first, each with its next episode and when it
    /// airs. `None` with nothing airing.
    pub(super) fn airing(&self, width: Pixels, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.airing.is_empty() {
            return None;
        }
        let w = if width < AIRING_NARROW_BELOW {
            AIRING_W_NARROW
        } else {
            AIRING_W
        };
        let now = self.now(cx);
        let tz = TimeZone::system();
        let cards: Vec<AnyElement> = self
            .airing
            .clone()
            .iter()
            .enumerate()
            .map(|(ix, card)| self.airing_card(ix, card, w, now, &tz, cx))
            .collect();
        let row = cover_row::cover_row(
            "home-airing-row",
            &self.airing_row,
            cards,
            (w, AIRING_GAP, width),
            cx.entity_id(),
            cx,
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(Self::section_header(
                    cx.t("home-airing"),
                    Some((
                        "home-airing-open",
                        cx.t("home-airing-open"),
                        HeaderLink::Page(Route::Schedule),
                    )),
                    cx,
                ))
                .child(row)
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_lines)] // The card's layout tree, top to bottom.
    fn airing_card(
        &self,
        ix: usize,
        card: &AiringCard,
        w: Pixels,
        now: SystemTime,
        tz: &TimeZone,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let r = px(9.0);
        let route = Route::Work(card.item.key);
        let art = cover::item_cover(&card.item, &self.images, false, r, cx);
        let out = card.out(now);
        let when = home::when(card.at, now, tz);
        let when_text = when_text(when, cx);
        let mut args = FluentArgs::new();
        args.set("episode", card.episode);
        let episode = cx.t_args(
            if out {
                "home-airing-out"
            } else {
                "home-airing-episode"
            },
            &args,
        );
        let when_color = match when {
            When::Ago(_) => c.success,
            When::In(_) => c.accent_hover,
            When::Tomorrow(_) | When::Day(..) => c.text_sub,
        };
        let badge = if card.behind > 0 && !out {
            let mut args = FluentArgs::new();
            args.set("count", card.behind);
            Some((cx.t_args("home-airing-behind", &args), c.accent_hover))
        } else if card.finale() {
            Some((cx.t("home-airing-finale"), c.status.repeating))
        } else {
            None
        };
        let group = SharedString::from(format!("airing-card-{ix}"));
        let lift = theme.shadows.lift.clone();
        let focus = self.airing_row.handle(ix, cx);
        let selector = format!("airing-when-{ix}:{when_text}");
        let cover = div()
            .relative()
            .flex_none()
            .w(w)
            .h(w * 1.5)
            .rounded(r)
            .group_hover(group.clone(), move |s| s.top(px(-4.0)).shadow(lift))
            .child(art)
            .when_some(badge, |d, (text, color)| {
                d.child(
                    overlay_badge(text, color, cx)
                        .debug_selector(move || format!("airing-badge-{ix}"))
                        .absolute()
                        .top(px(7.0))
                        .left(px(7.0)),
                )
            })
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .pt(px(26.0))
                    .px(px(9.0))
                    .pb(px(12.0))
                    .rounded_b(r)
                    .bg(linear_gradient(
                        180.0,
                        linear_color_stop(shade(0.0), 0.0),
                        linear_color_stop(shade(0.92), 1.0),
                    ))
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(theme.text.small)
                            .font_weight(theme.weights.bold)
                            .text_color(c.text)
                            .truncate()
                            .child(episode),
                    )
                    .child(
                        div()
                            .debug_selector(move || selector.clone())
                            .text_size(theme.text.small)
                            .font_weight(theme.weights.semibold)
                            .text_color(when_color)
                            .truncate()
                            .child(when_text),
                    ),
            )
            .when_some(card.watched(), |d, f| d.child(cover_bar(f, &theme)));
        super::super::focusable(
            div()
                .id(("airing", ix))
                .debug_selector(move || format!("airing-{ix}"))
                .track_focus(&focus)
                .group(group)
                .w(w)
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(7.0))
                .rounded(r)
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                .child(cover)
                .child({
                    let shown = card.item.title.clone();
                    div()
                        .debug_selector(move || format!("airing-{ix}-title:{shown}"))
                        .text_size(theme.text.caption)
                        .font_weight(theme.weights.medium)
                        .text_color(c.text)
                        .truncate()
                        .child(card.item.title.clone())
                }),
            &theme,
        )
        .into_any_element()
    }

    /// One in-progress grid, `width` wide: its title, "Show all", and up
    /// to two rows of cards. `None` when it has no works.
    pub(super) fn progress_grid(
        &self,
        tab: MediaKind,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let cards = match tab {
            MediaKind::Anime => self.anime.clone(),
            MediaKind::Manga => self.manga.clone(),
        };
        if cards.is_empty() {
            return None;
        }
        let (name, title, link) = match tab {
            MediaKind::Anime => ("anime-ip", "home-anime-progress", "home-anime-progress-all"),
            MediaKind::Manga => ("manga-ip", "home-manga-progress", "home-manga-progress-all"),
        };
        let card_w = grid_card(width);
        let mut shown: Vec<AnyElement> = cards
            .iter()
            .take(GRID_COLS * 2)
            .enumerate()
            .map(|(ix, card)| self.progress_card(name, ix, card, card_w, cx))
            .collect();
        // Rows of their own rather than one wrapping row: six cards that
        // fill the width exactly never wrap early on a rounding.
        let second = shown.split_off(shown.len().min(GRID_COLS));
        let rows: Vec<AnyElement> = [shown, second]
            .into_iter()
            .filter(|row| !row.is_empty())
            .map(|row| {
                div()
                    .flex()
                    .gap(GRID_GAP_X)
                    .children(row)
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .debug_selector(move || format!("home-{name}"))
                .w(width)
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(Self::section_header(
                    cx.t(title),
                    Some((link, cx.t("home-show-all"), HeaderLink::InProgress(tab))),
                    cx,
                ))
                .child(
                    div()
                        .debug_selector(move || format!("home-{name}-grid"))
                        .flex()
                        .flex_col()
                        .gap(GRID_GAP_Y)
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    /// "Anime in progress" and "Manga in progress" together: side by
    /// side when both fit, else one above the other.
    pub(super) fn progress_pair(&self, width: Pixels, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let side = pair_fits(width);
        let each = if side {
            (width - PAIR_GAP) / 2.0
        } else {
            width
        };
        let grids: Vec<AnyElement> = [MediaKind::Anime, MediaKind::Manga]
            .into_iter()
            .filter_map(|tab| self.progress_grid(tab, each, cx))
            .collect();
        if side && grids.len() == 2 {
            vec![
                div()
                    .debug_selector(|| "home-in-progress-pair".into())
                    .flex()
                    .gap(PAIR_GAP)
                    .children(grids)
                    .into_any_element(),
            ]
        } else if side {
            // One alone takes the whole width, still six across.
            [MediaKind::Anime, MediaKind::Manga]
                .into_iter()
                .filter_map(|tab| self.progress_grid(tab, width, cx))
                .collect()
        } else {
            grids
        }
    }

    /// The "+1" pill in the cover's top right corner, shown on hover:
    /// a click marks one more episode or chapter; at the work's length
    /// it is dimmed and says why.
    #[allow(clippy::too_many_arguments)] // The card's place, its work and its look.
    fn plus_button(
        &self,
        name: &'static str,
        ix: usize,
        key: RemoteKey,
        shown: u32,
        state: PlusOne,
        tab: MediaKind,
        group: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let ready = state == PlusOne::Ready;
        let tip = match (ready, tab) {
            (true, MediaKind::Anime) => "home-plus-one-anime",
            (true, MediaKind::Manga) => "home-plus-one-manga",
            (false, MediaKind::Anime) => "home-plus-one-done-anime",
            (false, MediaKind::Manga) => "home-plus-one-done-manga",
        };
        let pill = div()
            .id(("ip-plus", ix))
            .debug_selector(move || {
                if ready {
                    format!("{name}-plus-{ix}")
                } else {
                    format!("{name}-plus-done-{ix}")
                }
            })
            .absolute()
            .top(px(6.0))
            .right(px(6.0))
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded_full()
            .bg(if ready { c.accent } else { c.overlay })
            .text_size(theme.text.caption)
            .font_weight(theme.weights.bold)
            .text_color(if ready { c.on_accent } else { c.text_muted })
            .opacity(0.0)
            .group_hover(group.clone(), move |s| {
                s.opacity(if ready { 1.0 } else { 0.6 })
            })
            .tooltip(crate::ui::activity::tooltip(cx.t(tip)))
            .child(cx.t("home-plus-one"));
        if !ready {
            // Dimmed, and a click on it does not open the work either.
            return pill
                .on_click(|_, _, cx| cx.stop_propagation())
                .into_any_element();
        }
        // A tab stop after its card, shown while it has keyboard focus:
        // the card itself is reached with Tab, so its "+1" is too. The
        // ring is the text colour, as the accent one would not show
        // around an accent pill.
        let ring = crate::ui::focus_ring(theme)
            .into_iter()
            .map(|r| gpui::BoxShadow {
                color: c.text.into(),
                ..r
            })
            .collect::<Vec<_>>();
        let services = self.services.clone();
        pill.tab_index(0)
            .focus_visible(move |s| s.opacity(1.0).shadow(ring))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                services.update(cx, |s, cx| add_one(s, key, shown, cx));
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The card's layout tree, top to bottom.
    fn progress_card(
        &self,
        name: &'static str,
        ix: usize,
        card: &ProgressCard,
        w: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let r = px(7.0);
        let item = &card.item;
        let route = Route::Work(item.key);
        let play = home::play_target(item);
        let art = cover::item_cover(item, &self.images, false, r, cx);
        let mut args = FluentArgs::new();
        args.set("progress", item.progress);
        let count = match (item.tab, item.total) {
            (MediaKind::Anime, Some(total)) => {
                args.set("total", total);
                cx.t_args("home-progress-of", &args)
            }
            (MediaKind::Anime, None) => item.progress.to_string().into(),
            (MediaKind::Manga, _) => cx.t_args("home-progress-chapter", &args),
        };
        #[allow(clippy::cast_precision_loss)] // Episode and chapter counts.
        let fraction = item
            .total
            .filter(|t| *t > 0)
            .map(|t| item.progress as f32 / t as f32)
            .filter(|f| *f > 0.0);
        let badge = (card.new > 0).then(|| {
            let mut args = FluentArgs::new();
            args.set("count", card.new);
            cx.t_args("home-progress-new", &args)
        });
        let group = SharedString::from(format!("{name}-card-{ix}"));
        let lift = theme.shadows.lift.clone();
        let play_button = play.map(|to| {
            let label = cx.t("spotlight-continue-reading");
            div()
                .id(("ip-play", ix))
                .debug_selector(move || format!("{name}-play-{ix}"))
                .absolute()
                .inset_0()
                .m_auto()
                .size(px(38.0))
                .rounded_full()
                .bg(c.accent)
                .flex()
                .items_center()
                .justify_center()
                .opacity(0.0)
                .group_hover(group.clone(), |s| s.opacity(1.0))
                .cursor_pointer()
                .tooltip(crate::ui::activity::tooltip(label))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(Navigate(to));
                }))
                .child(icon(Icon::Play, 14.0, c.on_accent))
        });
        let plus = item
            .remote
            .and_then(|key| Some((key, plus_one(self.services.read(cx), key, item.progress)?)))
            .map(|(key, state)| {
                self.plus_button(name, ix, key, item.progress, state, item.tab, &group, cx)
            });
        let cover = div()
            .relative()
            .flex_none()
            .w(w)
            .h(w * 1.5)
            .rounded(r)
            .group_hover(group.clone(), move |s| s.top(px(-4.0)).shadow(lift))
            .child(art)
            .when_some(badge, |d, text| {
                d.child(
                    overlay_badge(text, c.accent_hover, cx)
                        .debug_selector(move || format!("{name}-new-{ix}"))
                        .absolute()
                        .top(px(6.0))
                        .left(px(6.0)),
                )
            })
            .child(
                div()
                    .absolute()
                    .right(px(5.0))
                    .bottom(px(10.0))
                    .h(px(19.0))
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .bg(c.overlay)
                    .text_size(theme.text.micro)
                    .font_weight(theme.weights.bold)
                    .text_color(c.text)
                    .whitespace_nowrap()
                    .child(count),
            )
            .when_some(fraction, |d, f| d.child(cover_bar(f, &theme)))
            .children(play_button)
            .children(plus);
        crate::ui::focusable(
            div()
                .id((name, ix))
                .debug_selector(move || format!("{name}-{ix}"))
                .group(group)
                .w(w)
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .rounded(r)
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Navigate(route))))
                .child(cover)
                .child({
                    let shown = item.title.clone();
                    div()
                        .debug_selector(move || format!("{name}-{ix}-title:{shown}"))
                        .text_size(theme.text.small)
                        .text_color(c.text_sub)
                        .truncate()
                        .child(item.title.clone())
                }),
            &theme,
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grids_pair_only_when_six_cards_fit_each() {
        assert!(pair_fits(px(1500.0)));
        assert!(pair_fits(px(1288.0)), "a 1600 px window beside the sidebar");
        assert!(!pair_fits(px(827.0)), "an 880 px window");
        assert!(!pair_fits(px(596.0)));
        let card = grid_card(px(730.0));
        assert!((card * 6.0 + GRID_GAP_X * 5.0 - px(730.0)).abs() < px(0.01));
        assert!(card >= GRID_MIN);
    }
}
