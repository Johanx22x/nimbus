// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sync conflicts dialog (ADR 0016): works both this device and the
//! tracker changed in ways the app does not settle by itself. Each shows
//! both values with when they changed, and two choices: keep this
//! device's, or keep the tracker's. Nothing of a work is sent until it is
//! answered; the rest of the sync goes on meanwhile.
//!
//! Escape closes it, as "Later" does, and focus goes back to the
//! activity chip. Its buttons are reached with Tab and pressed with
//! Enter or Space. A choice is made only on the conflict as it was
//! drawn: one that changed meanwhile is drawn again instead.

use std::time::SystemTime;

use domain::{
    conflict::{ConflictSide, Keep, SyncConflict},
    entry::{EntryConflict, EntryField, FieldValue},
};
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{ButtonKind, action_button, activity::ago, ghost_button, library::status_label};
use crate::{
    i18n::Translate,
    nav::MediaKind,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{Services, convert},
    theme::Theme,
};

/// What the dialog tells the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictEvent {
    /// Close it.
    Close,
}

/// The dialog.
pub struct ConflictDialog {
    services: Entity<Services>,
    scroll: SmoothScrollHandle,
    /// Tracked by the dialog's box: Tab stays inside it.
    trap: gpui::FocusHandle,
}

impl EventEmitter<ConflictEvent> for ConflictDialog {}

/// The widest the dialog gets: two sides side by side.
pub const CONFLICT_DIALOG_MAX: gpui::Pixels = px(560.0);

impl ConflictDialog {
    /// A dialog over the conflicts `services` reports. It follows them:
    /// one settled goes, and it closes itself when none is left.
    pub fn new(services: Entity<Services>, cx: &mut Context<Self>) -> Self {
        cx.observe(&services, |_, services, cx| {
            let s = services.read(cx);
            if s.status().conflicts.is_empty() && s.entry_conflicts().is_empty() {
                cx.emit(ConflictEvent::Close);
            }
            cx.notify();
        })
        .detach();
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        Self {
            services,
            scroll: SmoothScrollHandle::new(),
            trap,
        }
    }

    /// Settles `shown`, the conflict as drawn, as `keep` says. If what
    /// is stored changed since it was drawn, nothing is settled and the
    /// dialog draws it again, so the user answers what they see.
    pub fn choose(&mut self, shown: &SyncConflict, keep: Keep, cx: &mut Context<Self>) {
        let services = self.services.read(cx);
        let now = services
            .status()
            .conflicts
            .iter()
            .find(|c| c.work == shown.work);
        if now == Some(shown) {
            services.resolve_conflict(*shown, keep);
        }
        cx.notify();
    }

    /// Settles the entry question `shown` as drawn, as `keep` says; one
    /// that changed since is drawn again instead.
    pub fn choose_entry(&mut self, shown: &EntryConflict, keep: Keep, cx: &mut Context<Self>) {
        let services = self.services.read(cx);
        if services.entry_conflicts().contains(shown) {
            services.resolve_entry_conflict(shown.clone(), keep);
        }
        cx.notify();
    }
}

/// The title and tab of the tracker's work `c` is about.
fn entry_work_of(c: &EntryConflict, services: &Services) -> (SharedString, MediaKind) {
    let Some(key) = crate::services::entry::work_key(&c.key) else {
        return (SharedString::default(), MediaKind::Anime);
    };
    let language = services.title_language();
    let title = services
        .remote()
        .entries
        .iter()
        .find(|e| e.media.kind == key.kind && e.media.id == key.id)
        .and_then(|e| e.media.title.preferred_in(language))
        .unwrap_or_default();
    (title.to_owned().into(), convert::remote_tab(key.kind))
}

/// What a field of an entry question is called.
fn field_label(field: &EntryField, tab: MediaKind, cx: &App) -> SharedString {
    let anime = tab == MediaKind::Anime;
    match field {
        EntryField::Status => cx.t("entry-status"),
        EntryField::Progress => cx.t(if anime {
            "entry-episodes"
        } else {
            "entry-chapters"
        }),
        EntryField::Volumes => cx.t("entry-volumes"),
        EntryField::Score => cx.t("entry-score"),
        EntryField::Started => cx.t("entry-start-date"),
        EntryField::Completed => cx.t("entry-finish-date"),
        EntryField::Repeat => cx.t(if anime {
            "entry-rewatches"
        } else {
            "entry-rereads"
        }),
        EntryField::Notes => cx.t("entry-section-notes"),
        EntryField::Private => cx.t("entry-private"),
        EntryField::Hidden => cx.t("entry-hide"),
        EntryField::List(name) => name.clone().into(),
        EntryField::Delete => cx.t("conflict-entry-removal"),
        EntryField::Favourite => cx.t("entry-favourite-off"),
    }
}

/// One side's value of an entry question, as words.
fn field_value(field: &EntryField, v: &FieldValue, tab: MediaKind, cx: &App) -> SharedString {
    match (field, v) {
        (_, FieldValue::Status(Some(s))) => status_label(convert::to_remote_status(*s), tab, cx),
        (_, FieldValue::Status(None)) => cx.t("remote-work-not-in-lists"),
        (_, FieldValue::Count(n)) => n.to_string().into(),
        (_, FieldValue::Score(None)) => cx.t("entry-no-score"),
        (_, FieldValue::Score(Some(s))) => match s.smiley() {
            Some(face) => cx.t(super::entry::model::face_label(face)),
            None => super::entry::model::score_text(s.format(), Some(*s))
                .unwrap_or_default()
                .into(),
        },
        (_, FieldValue::Date(Some(d))) => d.to_string().into(),
        (_, FieldValue::Text(t)) if !t.is_empty() => t.clone().into(),
        (_, FieldValue::Date(None) | FieldValue::Text(_)) => cx.t("conflict-entry-none"),
        (EntryField::Delete, FieldValue::Flag(_)) => cx.t("conflict-entry-removed"),
        (EntryField::List(_), FieldValue::Flag(on)) => cx.t(if *on {
            "conflict-entry-in-list"
        } else {
            "conflict-entry-not-in-list"
        }),
        (_, FieldValue::Flag(on)) => cx.t(if *on {
            "conflict-entry-on"
        } else {
            "conflict-entry-off"
        }),
        (_, FieldValue::Fingerprint(_)) => cx.t("conflict-entry-changed"),
    }
}

/// "Changed 2 h ago", or that it is not known when.
fn changed_when(at: Option<domain::time::Timestamp>, now: SystemTime, cx: &App) -> SharedString {
    at.map_or_else(
        || cx.t("conflict-changed-unknown"),
        |at| {
            let mut args = FluentArgs::new();
            args.set(
                "when",
                ago(convert::to_system_time(at), now, cx).to_string(),
            );
            cx.t_args("conflict-changed", &args)
        },
    )
}

/// One side's column of an entry question: who, the value, and when.
fn entry_side(
    label: SharedString,
    value: SharedString,
    at: SharedString,
    cx: &App,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let col = theme.colors;
    div()
        .flex_1()
        .min_w(px(180.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(theme.spacing.md)
        .py(px(10.0))
        .rounded(theme.radii.lg)
        .bg(col.surface_low)
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(theme.weights.semibold)
                .text_color(col.text_sub)
                .child(label),
        )
        .child(
            div()
                .text_size(theme.text.body)
                .font_weight(theme.weights.semibold)
                .text_color(col.text)
                .line_clamp(3)
                .child(value),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(col.text_muted)
                .child(at),
        )
}

/// The title and tab of the local work `c` is about.
fn work_of(c: &SyncConflict, services: &Services) -> (SharedString, MediaKind) {
    services
        .local()
        .works
        .iter()
        .find(|w| w.work.id == c.work)
        .map_or((SharedString::default(), MediaKind::Manga), |w| {
            (w.work.title.clone().into(), convert::local_tab(w.work.kind))
        })
}

/// "12 chapters read", "Not started".
fn progress_text(n: u32, tab: MediaKind, cx: &App) -> SharedString {
    let mut args = FluentArgs::new();
    args.set("count", n);
    cx.t_args(
        if tab == MediaKind::Anime {
            "conflict-progress-anime"
        } else {
            "conflict-progress-manga"
        },
        &args,
    )
}

/// One side's column. `gone` draws the tracker's side of an entry it
/// no longer has.
fn side(
    label: SharedString,
    s: &ConflictSide,
    c: &SyncConflict,
    (tab, gone): (MediaKind, bool),
    now: SystemTime,
    cx: &App,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    let col = theme.colors;
    let when = s.changed_at.map_or_else(
        || cx.t("conflict-changed-unknown"),
        |at| {
            let mut args = FluentArgs::new();
            args.set(
                "when",
                ago(convert::to_system_time(at), now, cx).to_string(),
            );
            cx.t_args("conflict-changed", &args)
        },
    );
    let value = |text: SharedString, differs: bool| {
        div()
            .text_size(theme.text.body)
            .text_color(if differs { col.text } else { col.text_muted })
            .when(differs, |d| d.font_weight(theme.weights.semibold))
            .child(text)
    };
    div()
        .flex_1()
        .min_w(px(180.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(theme.spacing.md)
        .py(px(10.0))
        .rounded(theme.radii.lg)
        .bg(col.surface_low)
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(theme.weights.semibold)
                .text_color(col.text_sub)
                .child(label),
        )
        .when(gone, |d| {
            d.child(
                value(cx.t("conflict-removed"), true).debug_selector(|| "conflict-removed".into()),
            )
        })
        .when(!gone, |d| {
            d.child(value(progress_text(s.progress, tab, cx), c.progress))
                .child(value(
                    status_label(convert::to_remote_status(s.status), tab, cx),
                    c.status,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(col.text_muted)
                        .child(when),
                )
        })
}

impl ConflictDialog {
    fn row(
        &self,
        i: usize,
        c: &SyncConflict,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let (title, tab) = work_of(c, self.services.read(cx));
        let shown = *c;
        div()
            .debug_selector(|| "conflict-row".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .pb(theme.spacing.lg)
            .child(
                div()
                    .text_size(theme.text.body)
                    .font_weight(theme.weights.bold)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.sm)
                    .child(side(
                        cx.t("conflict-this-device"),
                        &c.device,
                        c,
                        (tab, false),
                        now,
                        cx,
                    ))
                    .child(side(
                        cx.t("conflict-the-tracker"),
                        &c.tracker,
                        c,
                        (tab, c.removed),
                        now,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(
                        action_button(
                            ("conflict-keep-tracker", i),
                            cx.t("conflict-keep-tracker"),
                            ButtonKind::Secondary,
                            cx,
                        )
                        .debug_selector(|| "conflict-keep-tracker".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose(&shown, Keep::Tracker, cx);
                        })),
                    )
                    .child(
                        action_button(
                            ("conflict-keep-device", i),
                            cx.t("conflict-keep-device"),
                            ButtonKind::Primary,
                            cx,
                        )
                        .debug_selector(|| "conflict-keep-device".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose(&shown, Keep::Device, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    /// The row of an entry question: the work, the field, both values
    /// with when they changed, and the two choices.
    fn entry_row(
        &self,
        i: usize,
        c: &EntryConflict,
        now: SystemTime,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let col = theme.colors;
        let (title, tab) = entry_work_of(c, self.services.read(cx));
        let field = field_label(&c.field, tab, cx);
        let device = field_value(&c.field, &c.device, tab, cx);
        let tracker = match (&c.field, &c.tracker_entry) {
            (EntryField::Delete, Some(e)) => match e.status {
                Some(s) => status_label(convert::to_remote_status(s), tab, cx),
                None => cx.t("conflict-entry-changed"),
            },
            _ => field_value(&c.field, &c.tracker, tab, cx),
        };
        let shown = c.clone();
        let shown_too = c.clone();
        div()
            .debug_selector(|| "conflict-entry-row".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .pb(theme.spacing.lg)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(theme.spacing.sm)
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(theme.text.body)
                            .font_weight(theme.weights.bold)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conflict-entry-field".into())
                            .flex_none()
                            .max_w(px(220.0))
                            .truncate()
                            .text_size(theme.text.caption)
                            .text_color(col.text_muted)
                            .child(field),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.sm)
                    .child(entry_side(
                        cx.t("conflict-this-device"),
                        device,
                        changed_when(Some(c.device_at), now, cx),
                        cx,
                    ))
                    .child(entry_side(
                        cx.t("conflict-the-tracker"),
                        tracker,
                        changed_when(c.tracker_at, now, cx),
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(
                        action_button(
                            ("conflict-entry-keep-tracker", i),
                            cx.t("conflict-keep-tracker"),
                            ButtonKind::Secondary,
                            cx,
                        )
                        .debug_selector(|| "conflict-entry-keep-tracker".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_entry(&shown, Keep::Tracker, cx);
                        })),
                    )
                    .child(
                        action_button(
                            ("conflict-entry-keep-device", i),
                            cx.t("conflict-keep-device"),
                            ButtonKind::Primary,
                            cx,
                        )
                        .debug_selector(|| "conflict-entry-keep-device".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_entry(&shown_too, Keep::Device, cx);
                        })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for ConflictDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let now = SystemTime::now();
        let conflicts = self.services.read(cx).status().conflicts.clone();
        let entry_conflicts = self.services.read(cx).entry_conflicts().to_vec();
        let mut rows: Vec<AnyElement> = conflicts
            .iter()
            .enumerate()
            .map(|(i, conflict)| self.row(i, conflict, now, cx))
            .collect();
        rows.extend(
            entry_conflicts
                .iter()
                .enumerate()
                .map(|(i, conflict)| self.entry_row(i, conflict, now, cx)),
        );
        let tall = (window.viewport_size().height - px(80.0)).max(px(240.0));
        let body = smooth_scroll(
            &self.scroll,
            div()
                .id("conflict-dialog-body")
                .debug_selector(|| "conflict-dialog-body".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(self.scroll.handle())
                .px(px(22.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .pb(theme.spacing.lg)
                        .text_size(theme.text.body)
                        .text_color(c.text_muted)
                        .child(cx.t("conflict-intro")),
                )
                .children(rows),
        );
        let body = super::scrollbar::scrollbar("conflict-dialog-body", self.scroll.handle(), body);
        super::focus_trap(div().id("conflict-dialog"), &self.trap)
            .debug_selector(|| "conflict-dialog".into())
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ConflictEvent::Close);
                }
            }))
            .w_full()
            .max_w(CONFLICT_DIALOG_MAX)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .py(px(22.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude()
            .child(
                div()
                    .debug_selector(|| "conflict-dialog-title".into())
                    .flex_none()
                    .px(px(22.0))
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .child(cx.t("conflict-title")),
            )
            .child(body)
            .child(
                div()
                    .flex_none()
                    .px(px(22.0))
                    .flex()
                    .justify_end()
                    .child(ghost_button(
                        "conflict-later",
                        cx.t("conflict-later"),
                        cx,
                        cx.listener(|_, _, _, cx| cx.emit(ConflictEvent::Close)),
                    )),
            )
    }
}

#[cfg(test)]
mod tests;
