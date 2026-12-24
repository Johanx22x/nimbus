// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work header's entry controls, as the design's option A: the
//! status menu with its coloured dot, the −/+ progress stepper, the score
//! in the account's format, the favourite heart and "Edit entry". Each
//! acts at once: the header reports an [`EntryAction`] and the page sends
//! it. Under them, the custom lists the work is in, as chips on at most
//! two lines, then "+N" for the rest.
//!
//! A work not in the lists shows the heart alone: the page puts its
//! "Add to Planning" before it. When the entry cannot be changed (signed
//! out, or the account not confirmed yet) every control is drawn dimmed,
//! out of the tab order, with the reason under them.

use std::rc::Rc;

use domain::entry::{EntryChange, EntryValues, WorkFacts};
use fluent_bundle::FluentArgs;
use gpui::{
    Anchor, AppContext as _, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, anchored, deferred, div, point,
    prelude::FluentBuilder as _, px,
};

use super::{
    controls::{self, CONTROL_H, DISABLED},
    model::{ChipRow, STATUSES, ScoreFormat, shown_status},
    score::{ScoreMenu, ScoreSet},
};
use crate::services::convert::to_domain_status;
use crate::{
    i18n::Translate as _,
    nav::MediaKind,
    theme::Theme,
    ui::{
        discover::filters::text_width,
        icons::{Icon, icon},
        library::{status_label, swatch},
        lists::list_label_in,
        select::{Select, SelectEvent},
    },
};

/// What a header control asks the page to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryAction {
    /// Change one field of the entry.
    Change(EntryChange),
    /// Mark the work a favourite, or not.
    Favourite(bool),
    /// Open the "Edit entry" dialog.
    Edit,
}

/// Why the entry cannot be changed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// No account.
    SignedOut,
    /// An account the tracker has not confirmed yet.
    Unconfirmed,
    /// The tracker cannot change entries from here.
    Unavailable,
    /// The account does not show adult works, and this may be one.
    Hidden,
    /// The entry is being removed: undo first.
    Deleting,
}

impl Blocked {
    /// The message id of the reason.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::SignedOut => "entry-blocked-signed-out",
            Self::Unconfirmed => "entry-blocked-unconfirmed",
            Self::Unavailable => "entry-blocked-unavailable",
            Self::Hidden => "entry-blocked-hidden",
            Self::Deleting => "entry-blocked-deleting",
        }
    }

    /// The services' reason, when it is one the header shows; `None` for
    /// a work not in the lists, which shows "Add to Planning" instead.
    #[must_use]
    pub const fn of(blocked: crate::services::entry::EditBlocked) -> Option<Self> {
        use crate::services::entry::EditBlocked as B;
        Some(match blocked {
            B::Unavailable => Self::Unavailable,
            B::SignedOut => Self::SignedOut,
            B::Unconfirmed => Self::Unconfirmed,
            B::Hidden => Self::Hidden,
            B::Deleting => Self::Deleting,
            B::NotListed => return None,
        })
    }
}

/// What the header shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderData {
    /// Anime or manga, for the labels.
    pub tab: MediaKind,
    /// The entry as the lists hold it now, queued edits included; `None`
    /// when the work is not in the lists.
    pub entry: Option<EntryValues>,
    /// How long the work is.
    pub facts: WorkFacts,
    /// The account's score format; `None` until it is known, and the
    /// score cannot be changed then.
    pub format: Option<ScoreFormat>,
    /// Whether the work is a favourite; `None` when favourites cannot be
    /// shown (no tracker, or one without them).
    pub favourite: Option<bool>,
    /// Whether the favourite can be changed now.
    pub can_favourite: bool,
    /// The account's custom lists of the kind, in its order.
    pub available: Vec<String>,
    /// Why nothing can be changed now, if so.
    pub blocked: Option<Blocked>,
    /// The width the header's details column has, for the lists line.
    pub width: Pixels,
}

/// The header's entry controls.
pub struct EntryHeader {
    data: Option<HeaderData>,
    status: Entity<Select>,
    score: Entity<ScoreMenu>,
    /// The "+N" chip's, so its tooltip shows with keyboard focus.
    more_focus: FocusHandle,
}

impl EventEmitter<EntryAction> for EntryHeader {}

fn status_options(tab: MediaKind, cx: &gpui::App) -> Vec<SharedString> {
    STATUSES.iter().map(|s| status_label(*s, tab, cx)).collect()
}

impl EntryHeader {
    /// Controls showing nothing yet.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let dots = {
            let theme = Theme::get(cx);
            STATUSES
                .iter()
                .map(|s| theme.colors.status.of(*s))
                .collect()
        };
        let status = cx.new(|cx| {
            Select::new(
                "entry-status",
                status_options(MediaKind::Anime, cx),
                None,
                cx.t("entry-status"),
                cx,
            )
            .with_dots(dots)
            .height(px(CONTROL_H))
        });
        cx.subscribe(&status, |this, _, SelectEvent::Picked(ix), cx| {
            let Some(status) = STATUSES.get(*ix).copied() else {
                return;
            };
            let status = to_domain_status(status);
            let same = this
                .data
                .as_ref()
                .and_then(|d| d.entry.as_ref())
                .is_some_and(|e| e.status == Some(status));
            if !same {
                this.emit(EntryAction::Change(EntryChange::Status(status)), cx);
            }
        })
        .detach();
        let score = cx.new(|cx| ScoreMenu::new(ScoreFormat::Point100, None, cx));
        cx.subscribe(&score, |this, _, ScoreSet(score), cx| {
            this.emit(EntryAction::Change(EntryChange::Score(*score)), cx);
        })
        .detach();
        Self {
            data: None,
            status,
            score,
            more_focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// What is shown.
    #[must_use]
    pub fn data(&self) -> Option<&HeaderData> {
        self.data.as_ref()
    }

    /// The status menu, for tests.
    #[must_use]
    pub fn status_menu(&self) -> &Entity<Select> {
        &self.status
    }

    /// The score box, for tests.
    #[must_use]
    pub fn score_menu(&self) -> &Entity<ScoreMenu> {
        &self.score
    }

    /// Shows `data`; redraws only when it changed.
    pub fn set(&mut self, data: HeaderData, cx: &mut Context<Self>) {
        if self.data.as_ref() == Some(&data) {
            return;
        }
        let tab_changed = self.data.as_ref().is_none_or(|d| d.tab != data.tab);
        let status = data
            .entry
            .as_ref()
            .and_then(|e| e.status)
            .and_then(|s| STATUSES.iter().position(|x| *x == shown_status(s)));
        let options = tab_changed.then(|| status_options(data.tab, cx));
        self.status.update(cx, |s, cx| {
            if let Some(options) = options {
                s.set_options(options, cx);
            }
            s.set_selected(status, cx);
        });
        let score = data.entry.as_ref().and_then(|e| e.score);
        let enabled = data.blocked.is_none() && data.format.is_some();
        let format = data
            .format
            .or(score.map(domain::entry::FormatScore::format))
            .unwrap_or(ScoreFormat::Point100);
        self.score.update(cx, |s, cx| {
            s.show(format, score, cx);
            s.set_enabled(enabled, cx);
        });
        self.data = Some(data);
        cx.notify();
    }

    fn emit(&self, action: EntryAction, cx: &mut Context<Self>) {
        if self.data.as_ref().is_some_and(|d| d.blocked.is_none()) {
            cx.emit(action);
        }
    }

    /// Steps the progress by `by`, held to 0 and the work's length.
    pub fn step_progress(&mut self, by: i32, cx: &mut Context<Self>) {
        let Some(d) = &self.data else {
            return;
        };
        let Some(e) = &d.entry else {
            return;
        };
        let now = e.progress;
        let next = now.saturating_add_signed(by);
        let next = d.facts.total.map_or(next, |t| next.min(t.max(now)));
        if next != now {
            self.emit(EntryAction::Change(EntryChange::Progress(next)), cx);
        }
    }

    /// Toggles the favourite.
    pub fn toggle_favourite(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.data else {
            return;
        };
        if let Some(on) = d.favourite
            && d.can_favourite
        {
            cx.emit(EntryAction::Favourite(!on));
        }
    }

    fn heart(data: &HeaderData, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let on = data.favourite?;
        let enabled = data.can_favourite;
        let why_not = cx.t(data
            .blocked
            .map_or("entry-blocked-unavailable", Blocked::reason));
        Some(
            controls::heart("entry-heart", on, enabled, Some(why_not), cx, {
                let this = cx.entity().downgrade();
                move |_, _, cx| {
                    let _ = this.update(cx, Self::toggle_favourite);
                }
            })
            .into_any_element(),
        )
    }

    /// The score's box, with why it cannot be changed when it cannot.
    fn score_cell(&self, data: &HeaderData, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let why_not = if let Some(b) = data.blocked {
            Some(cx.t(b.reason()))
        } else {
            data.format.is_none().then(|| cx.t("entry-score-waiting"))
        };
        div()
            .id("entry-score-cell")
            .debug_selector(|| "entry-score-cell".into())
            .when_some(why_not, |d, why| {
                d.tooltip(crate::ui::activity::tooltip(why))
            })
            .child(self.score.clone())
    }

    fn controls_row(
        &self,
        data: &HeaderData,
        entry: &EntryValues,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let enabled = data.blocked.is_none();
        let anime = data.tab == MediaKind::Anime;
        let shown = entry
            .status
            .map_or(tracker::ListStatus::Planning, shown_status);
        let status = if enabled {
            div()
                .w(px(150.0))
                .flex_none()
                .child(self.status.clone())
                .into_any_element()
        } else {
            controls::field_box("entry-status-off", false, cx)
                .w(px(150.0))
                .opacity(DISABLED)
                .child(
                    div()
                        .size(px(9.0))
                        .flex_none()
                        .rounded_full()
                        .bg(c.status.of(shown)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(status_label(shown, data.tab, cx)),
                )
                .into_any_element()
        };
        let count = entry.progress;
        let mut args = FluentArgs::new();
        args.set("count", count);
        let value = cx.t_args(
            if anime {
                "entry-progress-episode"
            } else {
                "entry-progress-chapter"
            },
            &args,
        );
        let of = data.facts.total.map(|t| {
            let mut a = FluentArgs::new();
            a.set("total", t);
            SharedString::from(format!(" {}", cx.t_args("entry-out-of", &a)))
        });
        let this = cx.entity().downgrade();
        let step = |by: i32| {
            let this = this.clone();
            Rc::new(
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                    let _ = this.update(cx, |t, cx| t.step_progress(by, cx));
                },
            ) as controls::OnClick
        };
        let stepper = controls::Stepper {
            id: "entry-progress".into(),
            value,
            of,
            can_less: count > 0,
            can_more: data.facts.total.is_none_or(|t| count < t),
            enabled,
            less: step(-1),
            more: step(1),
        }
        .inline(Some(px(if anime { 168.0 } else { 190.0 })), cx);
        let edit = controls::control(
            controls::field_box("entry-edit", false, cx)
                .debug_selector(|| "entry-edit".into())
                .justify_center()
                .when(enabled, |d| d.hover(move |s| s.border_color(c.text_muted)))
                .child(icon(Icon::Pencil, 15.0, c.text))
                .child(cx.t("entry-edit")),
            enabled,
            &theme,
            {
                let this = this.clone();
                move |_, _, cx| {
                    let _ = this.update(cx, |t, cx| t.emit(EntryAction::Edit, cx));
                }
            },
        );
        div()
            .debug_selector(|| "entry-controls".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(status)
            .child(stepper)
            .child(self.score_cell(data, cx))
            .children(Self::heart(data, cx))
            .child(edit)
    }

    /// The "In lists" line in a row `width` wide: the chips that fit on
    /// two lines, "+N" for the rest, "Add to list" and the pills.
    #[allow(clippy::too_many_lines)] // The chips, "+N", the add button and the pills.
    fn lists_line(
        data: &HeaderData,
        entry: &EntryValues,
        more_focus: &FocusHandle,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let size = theme.text.caption;
        let enabled = data.blocked.is_none();
        let w = |text: &str, weight: FontWeight| {
            f32::from(text_width(text, size, weight, window, &theme))
        };
        let lead_label = cx.t("work-in-lists");
        let add_label = cx.t("work-add-to-list");
        // In the account's order, as the dialog lists them.
        let mut names: Vec<&String> = entry.lists.iter().collect();
        names.sort_by_key(|n| {
            data.available
                .iter()
                .position(|a| a == *n)
                .unwrap_or(usize::MAX)
        });
        // A list gone from the account's keeps its chip, in a neutral
        // swatch, until the next sync drops it.
        let labels: Vec<(Option<usize>, SharedString)> = names
            .into_iter()
            .map(|name| {
                let ix = data.available.iter().position(|n| n == name);
                (ix, list_label_in(&data.available, name, cx))
            })
            .collect();
        // A chip: 11 px each side, the 9 px swatch and 7 px after it.
        let chip_w = |label: &str| w(label, theme.weights.regular) + 38.0;
        let widths: Vec<f32> = labels.iter().map(|(_, l)| chip_w(l)).collect();
        let pill = |label: &str| w(label, theme.weights.bold) + 33.0;
        let mut tail = Vec::new();
        if enabled {
            tail.push(w(&add_label, theme.weights.regular) + 24.0);
        }
        let hidden_label = cx.t("entry-hidden-pill");
        let private_label = cx.t("entry-private-pill");
        if entry.hidden {
            tail.push(pill(&hidden_label));
        }
        if entry.private {
            tail.push(pill(&private_label));
        }
        let row = ChipRow {
            width: f32::from(width),
            gap: f32::from(theme.spacing.sm),
            lead: w(&lead_label, theme.weights.regular),
            tail,
            max_lines: 2,
        };
        let more_label = |n: usize| {
            let mut a = FluentArgs::new();
            a.set("count", n);
            cx.t_args("entry-more-lists", &a)
        };
        let shown = row.fit(&widths, |n| {
            w(&more_label(n), theme.weights.semibold) + 22.0
        });
        let folded: Vec<SharedString> = labels[shown..].iter().map(|(_, l)| l.clone()).collect();
        let chip = |n: usize, ix: Option<usize>, label: SharedString, wide: bool| {
            let selector = ix.map_or_else(
                || format!("entry-list-chip-gone-{n}"),
                |ix| format!("entry-list-chip-{ix}"),
            );
            div()
                .id(("entry-list-chip", n))
                .debug_selector(move || selector.clone())
                .h(px(32.0))
                .max_w(width)
                .px(px(11.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.0))
                .rounded(theme.radii.chip)
                .bg(c.surface_raised)
                .text_size(size)
                .when(wide, |d| {
                    d.tooltip(crate::ui::activity::tooltip(label.clone()))
                })
                .child(
                    div()
                        .size(px(9.0))
                        .flex_none()
                        .rounded(px(3.0))
                        .bg(ix.map_or(c.text_muted, swatch)),
                )
                .child(div().min_w_0().truncate().child(label))
        };
        let pill_el = |id: &'static str, glyph: Icon, label: SharedString| {
            div()
                .debug_selector(move || id.into())
                .h(px(24.0))
                .px(px(8.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.0))
                .rounded(px(12.0))
                .bg(c.surface_raised)
                .text_size(theme.text.small)
                .font_weight(theme.weights.bold)
                .text_color(c.text_sub)
                .child(icon(glyph, 12.0, c.text_sub))
                .child(label)
        };
        let line_w = f32::from(width);
        let this = cx.entity().downgrade();
        div()
            .debug_selector(|| "entry-lists".into())
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .text_size(size)
                    .text_color(c.text_muted)
                    .child(lead_label),
            )
            .children(
                labels
                    .into_iter()
                    .zip(widths.iter())
                    .take(shown)
                    .enumerate()
                    .map(|(n, ((ix, label), cw))| chip(n, ix, label, *cw > line_w)),
            )
            .when(!folded.is_empty(), |d| {
                let n = folded.len();
                let tip = SharedString::from(folded.join(" · "));
                let ring = crate::ui::focus_ring(&theme);
                // The tooltip shows on hover, and while it has keyboard
                // focus.
                let focused = more_focus.is_focused(window) && window.last_input_was_keyboard();
                let shown_tip = focused.then(|| {
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .offset(point(px(0.0), px(36.0)))
                            .child(
                                div()
                                    .debug_selector(|| "entry-lists-more-tip".into())
                                    .px(theme.spacing.sm)
                                    .py(theme.spacing.xs)
                                    .rounded(theme.radii.sm)
                                    .border_1()
                                    .border_color(c.border_strong)
                                    .bg(c.surface)
                                    .text_size(theme.text.small)
                                    .text_color(c.text)
                                    .child(tip.clone()),
                            ),
                    )
                    .with_priority(1)
                });
                d.child(
                    div()
                        .id("entry-lists-more")
                        .debug_selector(move || format!("entry-lists-more:{n}"))
                        .track_focus(more_focus)
                        .focus_visible(move |s| s.shadow(ring))
                        .relative()
                        .h(px(32.0))
                        .px(px(11.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(theme.radii.chip)
                        .bg(c.surface_raised)
                        .text_size(size)
                        .font_weight(theme.weights.semibold)
                        .text_color(c.text_sub)
                        .tooltip(crate::ui::activity::tooltip(tip.clone()))
                        .child(more_label(n))
                        .children(shown_tip),
                )
            })
            .when(enabled, |d| {
                d.child(crate::ui::focusable(
                    div()
                        .id("entry-add-to-list")
                        .debug_selector(|| "entry-add-to-list".into())
                        .h(px(32.0))
                        .px(px(11.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(theme.radii.chip)
                        .border_1()
                        .border_dashed()
                        .border_color(c.border_strong)
                        .text_color(c.accent)
                        .text_size(size)
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.surface).border_color(c.accent))
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |t, cx| t.emit(EntryAction::Edit, cx));
                        })
                        .child(add_label),
                    &theme,
                ))
            })
            .when(entry.hidden, |d| {
                d.child(pill_el("entry-hidden-pill", Icon::EyeOff, hidden_label))
            })
            .when(entry.private, |d| {
                d.child(pill_el("entry-private-pill", Icon::Lock, private_label))
            })
    }

    fn reason(blocked: Option<Blocked>, cx: &gpui::App) -> Option<gpui::Div> {
        let theme = Theme::get(cx);
        blocked.map(|b| {
            div()
                .debug_selector(|| "entry-blocked".into())
                .text_size(theme.text.caption)
                .text_color(theme.colors.text_muted)
                .child(cx.t(b.reason()))
        })
    }
}

impl Render for EntryHeader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(data) = self.data.clone() else {
            return div().into_any_element();
        };
        let theme = Theme::get(cx).clone();
        let Some(entry) = data.entry.clone() else {
            // Not in the lists: the heart alone, after the page's add.
            return div()
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .children(Self::heart(&data, cx))
                .into_any_element();
        };
        let controls = self.controls_row(&data, &entry, cx);
        let lists = Self::lists_line(&data, &entry, &self.more_focus, data.width, window, cx);
        let reason = Self::reason(self.data.as_ref().and_then(|d| d.blocked), cx);
        div()
            .debug_selector(|| "entry-header".into())
            .w_full()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(controls)
            .children(reason)
            .child(lists)
            .into_any_element()
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)] // Pixel rows as whole numbers.
pub(crate) mod tests {
    use std::{cell::RefCell, rc::Rc};

    use domain::{entry::FormatScore, tracker::ListStatus as Dom};
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, size};

    use super::*;

    /// Thirty lists with long and decorative names, as the owner's.
    pub(crate) fn many_lists() -> Vec<String> {
        let mut names: Vec<String> = vec!["———☆☆———".into(), "———❀❀———".into()];
        names.extend((1..=28).map(|i| {
            if i % 7 == 0 {
                format!("Shows to come back to when the evenings are long, part {i}")
            } else {
                format!("Comfort {i}")
            }
        }));
        names
    }

    pub(crate) fn data(lists: &[String], ticked: usize) -> HeaderData {
        let e = EntryValues {
            status: Some(Dom::Current),
            progress: 7,
            score: FormatScore::new(ScoreFormat::Point10Decimal, 85),
            lists: lists.iter().take(ticked).cloned().collect(),
            ..EntryValues::default()
        };
        HeaderData {
            tab: MediaKind::Anime,
            entry: Some(e),
            facts: WorkFacts {
                total: Some(24),
                volumes: None,
                manga: false,
            },
            format: Some(ScoreFormat::Point10Decimal),
            favourite: Some(false),
            can_favourite: true,
            available: lists.to_vec(),
            blocked: None,
            width: px(600.0),
        }
    }

    struct Host(Entity<EntryHeader>, Pixels, gpui::FocusHandle);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            crate::ui::with_focus_keys(div())
                .track_focus(&self.2)
                .debug_selector(|| "host".into())
                .w(self.1)
                .child(self.0.clone())
        }
    }

    fn header(
        data: HeaderData,
        cx: &mut TestAppContext,
    ) -> (
        Entity<EntryHeader>,
        Rc<RefCell<Vec<EntryAction>>>,
        &mut VisualTestContext,
    ) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        let width = data.width;
        let h = cx.new(|cx| {
            let mut h = EntryHeader::new(cx);
            h.set(data, cx);
            h
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&h, move |_, a: &EntryAction, _| {
                sink.borrow_mut().push(a.clone());
            })
            .detach();
        });
        let host = h.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Host(host, width, focus)
        });
        cx.simulate_resize(size(px(1200.0), px(800.0)));
        cx.run_until_parked();
        (h, seen, cx)
    }

    /// Whether focus is on something inside the host, not the host.
    fn on_a_control(cx: &mut VisualTestContext) -> bool {
        cx.update(|w, cx| {
            let root = w.root::<Host>().flatten().unwrap();
            let host = root.read(cx).2.clone();
            host.contains_focused(w, cx) && !host.is_focused(w)
        })
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let b = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        cx.simulate_click(b.center(), Modifiers::none());
    }

    #[gpui::test]
    fn the_stepper_and_the_heart_act_at_once(cx: &mut TestAppContext) {
        let (_, seen, cx) = header(data(&[], 0), cx);
        assert!(cx.debug_bounds("entry-score:8.5").is_some());
        click(cx, "entry-progress-plus");
        click(cx, "entry-progress-minus");
        click(cx, "entry-heart:false");
        click(cx, "entry-edit");
        assert_eq!(
            *seen.borrow(),
            [
                EntryAction::Change(EntryChange::Progress(8)),
                EntryAction::Change(EntryChange::Progress(6)),
                EntryAction::Favourite(true),
                EntryAction::Edit
            ]
        );
    }

    #[gpui::test]
    fn progress_stops_at_the_last_episode(cx: &mut TestAppContext) {
        let mut d = data(&[], 0);
        if let Some(e) = d.entry.as_mut() {
            e.progress = 24;
        }
        let (h, seen, cx) = header(d, cx);
        h.update(cx, |h, cx| h.step_progress(1, cx));
        click(cx, "entry-progress-plus");
        assert!(seen.borrow().is_empty());
    }

    #[gpui::test]
    fn the_status_menu_reports_a_new_status_only(cx: &mut TestAppContext) {
        let (h, seen, cx) = header(data(&[], 0), cx);
        let menu = h.read_with(cx, |h, _| h.status_menu().clone());
        // Watching is first: picking it again sends nothing.
        menu.update(cx, |m, cx| m.pick(0, cx));
        menu.update(cx, |m, cx| m.pick(2, cx));
        assert_eq!(
            *seen.borrow(),
            [EntryAction::Change(EntryChange::Status(Dom::Completed))]
        );
    }

    #[gpui::test]
    fn signed_out_nothing_acts_and_nothing_takes_focus(cx: &mut TestAppContext) {
        let mut d = data(&many_lists(), 3);
        d.blocked = Some(Blocked::SignedOut);
        d.can_favourite = false;
        let (h, seen, cx) = header(d, cx);
        assert!(cx.debug_bounds("entry-blocked").is_some());
        assert!(cx.debug_bounds("entry-add-to-list").is_none());
        click(cx, "entry-progress-plus");
        click(cx, "entry-heart:false");
        click(cx, "entry-edit");
        h.update(cx, EntryHeader::toggle_favourite);
        assert!(seen.borrow().is_empty());
        // Tab finds no control of the header.
        for _ in 0..12 {
            cx.simulate_keystrokes("tab");
            assert!(!on_a_control(cx), "a disabled control took focus");
        }
    }

    #[gpui::test]
    fn tab_walks_the_controls_when_they_can_be_used(cx: &mut TestAppContext) {
        let (_, _, cx) = header(data(&many_lists(), 3), cx);
        let mut stops = 0;
        for _ in 0..12 {
            cx.simulate_keystrokes("tab");
            if on_a_control(cx) {
                stops += 1;
            }
        }
        assert!(stops > 0);
    }

    #[gpui::test]
    fn thirty_lists_take_two_lines_then_plus_n(cx: &mut TestAppContext) {
        let lists = many_lists();
        let (_, _, cx) = header(data(&lists, 30), cx);
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
        let host = cx.debug_bounds("host").unwrap();
        let line = cx.debug_bounds("entry-lists").unwrap();
        let mut tops: Vec<i32> = Vec::new();
        let mut shown = 0;
        for i in 0..30 {
            if let Some(b) =
                cx.debug_bounds(Box::leak(format!("entry-list-chip-{i}").into_boxed_str()))
            {
                shown += 1;
                assert!(b.right() <= host.right() + px(0.5), "chip {i}: {b:?}");
                tops.push(f32::from(b.top()).round() as i32);
            }
        }
        let more = Box::leak(format!("entry-lists-more:{}", 30 - shown).into_boxed_str());
        let plus = cx.debug_bounds(more).expect("+N for the rest");
        let add = cx
            .debug_bounds("entry-add-to-list")
            .expect("the add button");
        tops.push(f32::from(plus.top()).round() as i32);
        tops.push(f32::from(add.top()).round() as i32);
        tops.sort_unstable();
        tops.dedup();
        assert!((1..30).contains(&shown), "{shown} shown");
        assert_eq!(tops.len(), 2, "{} lines: {tops:?}", tops.len());
        assert!(line.size.height <= px(32.0 * 2.0 + 8.0 + 0.5), "{line:?}");
    }

    #[gpui::test]
    fn the_plus_n_chip_takes_focus_and_shows_the_rest(cx: &mut TestAppContext) {
        let lists = many_lists();
        let (h, _, cx) = header(data(&lists, 30), cx);
        let more = h.read_with(cx, |h, _| h.more_focus.clone());
        let mut reached = false;
        for _ in 0..30 {
            cx.simulate_keystrokes("tab");
            cx.update(|w, cx| {
                let _ = w.draw(cx);
            });
            if cx.update(|w, _| more.is_focused(w)) {
                reached = true;
                break;
            }
        }
        assert!(reached, "+N is a tab stop");
        assert!(
            cx.debug_bounds("entry-lists-more-tip").is_some(),
            "its tooltip"
        );
        cx.simulate_keystrokes("tab");
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
        assert!(cx.debug_bounds("entry-lists-more-tip").is_none());
    }

    #[gpui::test]
    fn a_ticked_list_gone_from_the_account_keeps_a_neutral_chip(cx: &mut TestAppContext) {
        let lists = vec!["Comfort".to_owned(), "Rewatch".to_owned()];
        let mut d = data(&lists, 0);
        if let Some(e) = d.entry.as_mut() {
            e.lists.insert("Gone".into());
        }
        let (_, _, cx) = header(d, cx);
        assert!(cx.debug_bounds("entry-list-chip-gone-0").is_some());
        assert!(
            cx.debug_bounds("entry-list-chip-0").is_none(),
            "not drawn as the first list"
        );
    }

    #[gpui::test]
    fn a_few_lists_show_whole_with_no_plus(cx: &mut TestAppContext) {
        let lists = many_lists();
        let (_, _, cx) = header(data(&lists, 2), cx);
        assert!(cx.debug_bounds("entry-list-chip-0").is_some());
        assert!(cx.debug_bounds("entry-list-chip-1").is_some());
        for n in 1..=30 {
            let s = Box::leak(format!("entry-lists-more:{n}").into_boxed_str());
            assert!(cx.debug_bounds(s).is_none());
        }
    }

    #[gpui::test]
    fn a_work_not_in_the_lists_shows_the_heart_alone(cx: &mut TestAppContext) {
        let mut d = data(&[], 0);
        d.entry = None;
        d.favourite = Some(true);
        let (_, seen, cx) = header(d, cx);
        assert!(cx.debug_bounds("entry-controls").is_none());
        click(cx, "entry-heart:true");
        assert_eq!(*seen.borrow(), [EntryAction::Favourite(false)]);
    }

    #[gpui::test]
    fn the_score_waits_for_the_accounts_format(cx: &mut TestAppContext) {
        let mut d = data(&[], 0);
        d.format = None;
        let (h, seen, cx) = header(d, cx);
        let menu = h.read_with(cx, |h, _| h.score_menu().clone());
        menu.update(cx, ScoreMenu::toggle);
        assert!(!menu.read_with(cx, |m, _| m.is_open()));
        assert!(seen.borrow().is_empty());
    }

    #[gpui::test]
    fn the_chips_follow_the_accounts_order(cx: &mut TestAppContext) {
        let lists = many_lists();
        let mut d = data(&lists, 0);
        if let Some(e) = d.entry.as_mut() {
            e.lists = [lists[5].clone(), lists[1].clone()].into_iter().collect();
        }
        let (h, _, cx) = header(d, cx);
        let _ = h;
        let a = cx
            .debug_bounds("entry-list-chip-1")
            .expect("the second list");
        let b = cx
            .debug_bounds("entry-list-chip-5")
            .expect("the sixth list");
        assert!(a.left() < b.left() || a.top() < b.top());
    }
}
