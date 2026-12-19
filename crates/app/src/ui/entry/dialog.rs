// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Edit entry" dialog, as the design's option A: everything the
//! header does not show, edited together and sent on Save. Progress
//! (status, episodes or chapters, volumes for manga, rewatches or
//! rereads, the score), the start and finish dates with "Today", the
//! notes, the custom lists and the two visibility switches; Delete asks
//! first, in the dialog's place.
//!
//! It is styled as the list dialog: a title that stays put, a body that
//! scrolls, and the actions at the foot always in reach, never taller
//! than the window. The custom lists scroll on their own past a few
//! rows, so an account with dozens of lists does not push the switches
//! out of sight. Every row is a tab stop that Space ticks.

use std::rc::Rc;

use domain::entry::{EntryChange, EntryValues, MAX_COUNT, MAX_NOTES, MAX_REPEAT, WorkFacts};
use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use tracker::ListStatus;

use super::{
    controls::{self, CONTROL_H},
    model::{self, STATUSES, ScoreFormat, date_text, parse_date, shown_status, today},
    score::{ScoreEditor, ScoreSet},
};
use crate::services::convert::to_domain_status;
use crate::{
    i18n::Translate as _,
    images::ImageCache,
    nav::MediaKind,
    scroll::{SmoothScrollHandle, smooth_scroll},
    theme::Theme,
    ui::{
        cover,
        discover::filters::text_width,
        icons::{Icon, icon, icon_button},
        input::{FieldEvent, TextField},
        library::{status_label, swatch},
        lists::list_labels,
        scrollbar,
        select::{Select, SelectEvent},
    },
};

/// The widest the dialog gets, as the design's.
pub const DIALOG_MAX: f32 = 640.0;

/// The widest the delete confirmation gets.
pub const CONFIRM_MAX: f32 = 440.0;

/// Below this inner width the dialog's grids go to one column.
pub const TWO_COLUMNS_FROM: f32 = 520.0;

/// One custom list row's height.
pub const LIST_ROW: f32 = 36.0;

/// The most rows the custom lists show before they scroll: eight and a
/// half, so the cut row says there is more.
pub const LIST_ROWS_SHOWN: f32 = 8.5;

/// What the dialog edits.
#[derive(Clone)]
pub struct EditRequest {
    /// The work's title, as the page shows it.
    pub title: String,
    /// Anime or manga.
    pub tab: MediaKind,
    /// The work's cover, for the thumbnail.
    pub cover: Option<tracker::ImageUrl>,
    /// The entry as the lists hold it, queued edits included.
    pub values: EntryValues,
    /// How long the work is.
    pub facts: WorkFacts,
    /// The account's score format; `None` until it is known, and the
    /// score cannot be changed then.
    pub format: Option<ScoreFormat>,
    /// The account's custom lists of the kind, in its order.
    pub available: Vec<String>,
}

/// What the dialog tells its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryDialogEvent {
    /// Close it, nothing to send.
    Close,
    /// Send these changes, one per field, in order.
    Save(Vec<EntryChange>),
    /// Delete the entry.
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Edit,
    ConfirmDelete,
}

/// The numbers typed in the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Number {
    Progress,
    Volumes,
    Repeat,
}

/// The dialog.
pub struct EntryDialog {
    request: EditRequest,
    images: Entity<ImageCache>,
    draft: EntryValues,
    step: Step,
    status: Entity<Select>,
    score: Entity<ScoreEditor>,
    progress: Entity<TextField>,
    volumes: Entity<TextField>,
    repeat: Entity<TextField>,
    start: Entity<TextField>,
    finish: Entity<TextField>,
    /// `None` when the notes hold line breaks: a one-line field would
    /// turn them into spaces, so they are shown, not edited.
    notes: Option<Entity<TextField>>,
    start_bad: bool,
    finish_bad: bool,
    /// Set while fields are rewritten from the draft.
    syncing: bool,
    scroll: SmoothScrollHandle,
    lists_scroll: ScrollHandle,
    trap: FocusHandle,
}

impl EventEmitter<EntryDialogEvent> for EntryDialog {}

impl EntryDialog {
    /// A dialog over `request`.
    #[allow(clippy::too_many_lines)] // One field after another, each wired.
    pub fn new(
        request: EditRequest,
        images: Entity<ImageCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = request.values.clone();
        let dots = {
            let theme = Theme::get(cx);
            STATUSES
                .iter()
                .map(|s| theme.colors.status.of(*s))
                .collect()
        };
        let options = STATUSES
            .iter()
            .map(|s| status_label(*s, request.tab, cx))
            .collect();
        let selected = draft
            .status
            .and_then(|d| STATUSES.iter().position(|s| *s == shown_status(d)));
        let status = cx.new(|cx| {
            Select::new(
                "entry-dialog-status",
                options,
                selected,
                cx.t("entry-status"),
                cx,
            )
            .with_dots(dots)
            .height(px(CONTROL_H))
        });
        cx.subscribe(&status, |this, _, SelectEvent::Picked(ix), cx| {
            if let Some(s) = STATUSES.get(*ix).copied() {
                this.set_status(s, cx);
            }
        })
        .detach();
        let shown_format = request
            .format
            .or(draft.score.map(domain::entry::FormatScore::format))
            .unwrap_or(ScoreFormat::Point100);
        let can_score = request.format.is_some();
        let score = cx.new(|cx| {
            let mut e = ScoreEditor::new("entry-dialog-score", shown_format, draft.score, cx);
            e.set_enabled(can_score, cx);
            e
        });
        cx.subscribe(&score, |this, _, ScoreSet(p), cx| {
            this.draft.score = *p;
            cx.notify();
        })
        .detach();
        let number = |which: Number, cx: &mut Context<Self>| {
            let field = cx.new(|cx| TextField::new("0".into(), 5, cx));
            cx.subscribe(&field, move |this, field, event, cx| {
                if this.syncing || *event != FieldEvent::Changed {
                    return;
                }
                let typed = field.read(cx).text().trim().to_owned();
                if let Ok(n) = typed.parse::<u32>() {
                    this.set_number(which, n, false, cx);
                } else if typed.is_empty() {
                    this.set_number(which, 0, false, cx);
                }
            })
            .detach();
            field
        };
        let progress = number(Number::Progress, cx);
        let volumes = number(Number::Volumes, cx);
        let repeat = number(Number::Repeat, cx);
        let date = |which: DateFieldKind, cx: &mut Context<Self>| {
            let field = cx.new(|cx| TextField::new(cx.t("entry-date-placeholder"), 10, cx));
            cx.subscribe(&field, move |this, field, event, cx| {
                if this.syncing || *event != FieldEvent::Changed {
                    return;
                }
                let typed = field.read(cx).text().to_owned();
                let parsed = parse_date(&typed);
                let bad = parsed.is_none();
                match which {
                    DateFieldKind::Start => {
                        this.start_bad = bad;
                        if let Some(d) = parsed {
                            this.draft.started = d;
                        }
                    }
                    DateFieldKind::Finish => {
                        this.finish_bad = bad;
                        if let Some(d) = parsed {
                            this.draft.completed = d;
                        }
                    }
                }
                cx.notify();
            })
            .detach();
            field
        };
        let start = date(DateFieldKind::Start, cx);
        let finish = date(DateFieldKind::Finish, cx);
        let notes = (!draft.notes.contains('\n')).then(|| {
            let field = cx.new(|cx| TextField::new(cx.t("entry-notes-placeholder"), MAX_NOTES, cx));
            cx.subscribe(&field, |this, field, event, cx| {
                if !this.syncing && *event == FieldEvent::Changed {
                    field.read(cx).text().clone_into(&mut this.draft.notes);
                    cx.notify();
                }
            })
            .detach();
            field
        });
        let trap = cx.focus_handle();
        crate::ui::hold_focus(&trap, cx);
        window.focus(&trap, cx);
        let mut this = Self {
            request,
            images,
            draft,
            step: Step::Edit,
            status,
            score,
            progress,
            volumes,
            repeat,
            start,
            finish,
            notes,
            start_bad: false,
            finish_bad: false,
            syncing: false,
            scroll: SmoothScrollHandle::new(),
            lists_scroll: ScrollHandle::new(),
            trap,
        };
        this.sync_fields(true, cx);
        this
    }

    /// The draft as edited so far.
    #[must_use]
    pub fn draft(&self) -> &EntryValues {
        &self.draft
    }

    /// Whether the delete confirmation is shown.
    #[must_use]
    pub fn confirming(&self) -> bool {
        self.step == Step::ConfirmDelete
    }

    /// The handle the dialog's box tracks, for focus tests.
    #[cfg(test)]
    pub(crate) fn trap(&self) -> &FocusHandle {
        &self.trap
    }

    /// The fields, for tests: progress, volumes, rewatches, start and
    /// finish dates.
    #[cfg(test)]
    pub(crate) fn fields(&self) -> [&Entity<TextField>; 5] {
        [
            &self.progress,
            &self.volumes,
            &self.repeat,
            &self.start,
            &self.finish,
        ]
    }

    /// Rewrites the fields from the draft; the dates too when `dates`.
    fn sync_fields(&mut self, dates: bool, cx: &mut Context<Self>) {
        self.syncing = true;
        let set = |f: &Entity<TextField>, text: String, cx: &mut Context<Self>| {
            if f.read(cx).text() != text {
                f.update(cx, |f, cx| {
                    f.clear(cx);
                    f.insert(&text, cx);
                });
            }
        };
        set(&self.progress, self.draft.progress.to_string(), cx);
        set(&self.volumes, self.draft.volumes.to_string(), cx);
        set(&self.repeat, self.draft.repeat.to_string(), cx);
        if dates {
            set(&self.start, date_text(self.draft.started), cx);
            set(&self.finish, date_text(self.draft.completed), cx);
            self.start_bad = false;
            self.finish_bad = false;
        }
        if let Some(notes) = self.notes.clone() {
            let text = self.draft.notes.clone();
            set(&notes, text, cx);
        }
        self.syncing = false;
    }

    /// Lays `change` on the draft with its side effects.
    fn edit(&mut self, change: &EntryChange) {
        if let Some(today) = today() {
            model::edit(&mut self.draft, change, self.request.facts, today);
        } else {
            self.draft.apply(change);
        }
    }

    /// Sets the status, with the dates it implies.
    pub fn set_status(&mut self, status: ListStatus, cx: &mut Context<Self>) {
        let before = (self.draft.started, self.draft.completed);
        self.edit(&EntryChange::Status(to_domain_status(status)));
        let dates = before != (self.draft.started, self.draft.completed);
        self.sync_fields(dates, cx);
        self.sync_status(cx);
        cx.notify();
    }

    fn sync_status(&self, cx: &mut Context<Self>) {
        let ix = self
            .draft
            .status
            .and_then(|d| STATUSES.iter().position(|s| *s == shown_status(d)));
        self.status.update(cx, |s, cx| s.set_selected(ix, cx));
    }

    /// Sets a number as typed (`rewrite` false) or stepped.
    fn set_number(&mut self, which: Number, n: u32, rewrite: bool, cx: &mut Context<Self>) {
        let facts = self.request.facts;
        let before = (self.draft.status, self.draft.started, self.draft.completed);
        let held = |n: u32, total: Option<u32>, max: u32| total.map_or(n, |t| n.min(t)).min(max);
        match which {
            Number::Progress => {
                let n = held(n, facts.total.filter(|t| *t > 0), MAX_COUNT);
                self.edit(&EntryChange::Progress(n));
            }
            Number::Volumes => {
                let n = held(n, facts.volumes.filter(|t| *t > 0), MAX_COUNT);
                self.edit(&EntryChange::Volumes(n));
            }
            Number::Repeat => self.edit(&EntryChange::Repeat(n.min(MAX_REPEAT))),
        }
        let after = (self.draft.status, self.draft.started, self.draft.completed);
        if after != before {
            self.sync_status(cx);
        }
        // A typed number past the end is held there: show it.
        let shown = match which {
            Number::Progress => self.draft.progress,
            Number::Volumes => self.draft.volumes,
            Number::Repeat => self.draft.repeat,
        };
        if rewrite || shown != n || after.1 != before.1 || after.2 != before.2 {
            self.sync_fields(after.1 != before.1 || after.2 != before.2, cx);
        }
        cx.notify();
    }

    /// Steps a number by `by`.
    fn step(&mut self, which: Number, by: i32, cx: &mut Context<Self>) {
        let now = match which {
            Number::Progress => self.draft.progress,
            Number::Volumes => self.draft.volumes,
            Number::Repeat => self.draft.repeat,
        };
        self.set_number(which, now.saturating_add_signed(by), true, cx);
    }

    /// Fills a date with today.
    pub fn today(&mut self, which: DateFieldKind, cx: &mut Context<Self>) {
        let Some(today) = today() else {
            return;
        };
        match which {
            DateFieldKind::Start => self.draft.started = Some(today),
            DateFieldKind::Finish => self.draft.completed = Some(today),
        }
        match which {
            DateFieldKind::Start => self.start_bad = false,
            DateFieldKind::Finish => self.finish_bad = false,
        }
        self.sync_fields(true, cx);
        cx.notify();
    }

    /// Ticks or unticks a custom list.
    pub fn toggle_list(&mut self, list: &str, cx: &mut Context<Self>) {
        if !self.request.available.iter().any(|n| n == list) {
            return;
        }
        if !self.draft.lists.remove(list) {
            self.draft.lists.insert(list.to_owned());
        }
        cx.notify();
    }

    /// Flips "Hide from status lists".
    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.draft.hidden = !self.draft.hidden;
        cx.notify();
    }

    /// Flips "Private".
    pub fn toggle_private(&mut self, cx: &mut Context<Self>) {
        self.draft.private = !self.draft.private;
        cx.notify();
    }

    /// Sends the edits, or just closes when there are none. A date that
    /// is not a date holds Save back.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.start_bad || self.finish_bad {
            return;
        }
        let changes = model::changes(&self.request.values, &self.draft);
        if changes.is_empty() {
            cx.emit(EntryDialogEvent::Close);
        } else {
            cx.emit(EntryDialogEvent::Save(changes));
        }
    }

    /// Closes without sending anything.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(EntryDialogEvent::Close);
    }

    /// Asks to delete the entry.
    pub fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::ConfirmDelete;
        window.focus(&self.trap, cx);
        cx.notify();
    }

    /// Back from the delete confirmation to the editor.
    pub fn keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::Edit;
        window.focus(&self.trap, cx);
        cx.notify();
    }

    /// Deletes the entry.
    pub fn delete(&mut self, cx: &mut Context<Self>) {
        cx.emit(EntryDialogEvent::Delete);
    }

    fn key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
            match self.step {
                Step::Edit => self.cancel(cx),
                Step::ConfirmDelete => self.keep(window, cx),
            }
            cx.stop_propagation();
        }
    }

    /// A labelled cell of a grid, `width` wide.
    fn cell(label: SharedString, width: Pixels, body: impl IntoElement, cx: &App) -> gpui::Div {
        div()
            .w(width)
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(controls::field_label(label, cx))
            .child(body)
    }

    /// A number field's box, as the design's value boxes.
    fn number_box(id: &'static str, field: &Entity<TextField>, cx: &App) -> gpui::Div {
        let theme = Theme::get(cx);
        div()
            .debug_selector(move || id.into())
            .w_full()
            .child(field.clone())
            .text_size(theme.text.body)
            .font_weight(theme.weights.bold)
    }

    fn stepper(&self, which: Number, cx: &mut Context<Self>) -> gpui::Div {
        let (id, value, total, field) = match which {
            Number::Progress => (
                "entry-dialog-progress",
                self.draft.progress,
                self.request.facts.total,
                &self.progress,
            ),
            Number::Volumes => (
                "entry-dialog-volumes",
                self.draft.volumes,
                self.request.facts.volumes,
                &self.volumes,
            ),
            Number::Repeat => ("entry-dialog-repeat", self.draft.repeat, None, &self.repeat),
        };
        let this = cx.entity().downgrade();
        let step = |by: i32| {
            let this = this.clone();
            Rc::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |t, cx| t.step(which, by, cx));
            }) as controls::OnClick
        };
        let of = total.map(|t| {
            let mut a = FluentArgs::new();
            a.set("total", t);
            cx.t_args("entry-of-total", &a)
        });
        controls::Stepper {
            id: id.into(),
            value: SharedString::default(),
            of,
            can_less: value > 0,
            can_more: total.is_none_or(|t| value < t),
            enabled: true,
            less: step(-1),
            more: step(1),
        }
        .boxed(Self::number_box(id, field, cx), cx)
    }

    fn date(&self, which: DateFieldKind, width: Pixels, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (label, field, bad, id) = match which {
            DateFieldKind::Start => (
                "entry-start-date",
                &self.start,
                self.start_bad,
                "entry-start",
            ),
            DateFieldKind::Finish => (
                "entry-finish-date",
                &self.finish,
                self.finish_bad,
                "entry-finish",
            ),
        };
        let today_button = crate::ui::focusable(
            div()
                .id(SharedString::from(format!("{id}-today")))
                .debug_selector(move || format!("{id}-today"))
                .h(px(44.0))
                .px(px(10.0))
                .flex()
                .flex_none()
                .items_center()
                .rounded(theme.radii.lg)
                .border_1()
                .border_color(c.border_strong)
                .text_size(theme.text.caption)
                .font_weight(theme.weights.semibold)
                .text_color(c.text_sub)
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_raised))
                .on_click(cx.listener(move |this, _, _, cx| this.today(which, cx)))
                .child(cx.t("entry-today")),
            &theme,
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .debug_selector(move || id.into())
                            .flex_1()
                            .min_w_0()
                            .child(field.clone()),
                    )
                    .child(today_button),
            )
            .when(bad, |d| {
                d.child(
                    div()
                        .debug_selector(move || format!("{id}-invalid"))
                        .text_size(theme.text.small)
                        .text_color(c.error)
                        .child(cx.t("entry-date-invalid")),
                )
            });
        Self::cell(cx.t(label), width, body, cx)
    }

    /// The custom lists: a checkbox row per list, scrolling on its own
    /// past [`LIST_ROWS_SHOWN`] rows. `width` is the column's.
    #[allow(clippy::too_many_lines)] // The rows, their scroll and the heading.
    fn lists(&self, width: Pixels, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let available = &self.request.available;
        let labels = list_labels(available, cx);
        let on = available
            .iter()
            .filter(|n| self.draft.lists.contains(*n))
            .count();
        let mut args = FluentArgs::new();
        args.set("on", on);
        args.set("total", available.len());
        let count = (!available.is_empty()).then(|| cx.t_args("entry-lists-count", &args));
        // The name's room: the row less its padding, the box, the swatch
        // and the gaps between them.
        let room = width - px(6.0 * 2.0 + 16.0 + 9.0 + 10.0 * 2.0) - scrollbar::LANE;
        let rows = available
            .iter()
            .zip(labels)
            .enumerate()
            .map(|(ix, (name, label))| {
                let ticked = self.draft.lists.contains(name);
                let cut = text_width(
                    &label,
                    theme.text.body,
                    theme.weights.regular,
                    window,
                    &theme,
                ) > room;
                let name = name.clone();
                let row = div()
                    .id(("entry-list", ix))
                    .debug_selector(move || format!("entry-list-{ix}:{ticked}"))
                    .h(px(LIST_ROW))
                    .flex_none()
                    .px(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .rounded(theme.radii.chip)
                    .text_size(theme.text.body)
                    .text_color(c.text)
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_raised))
                    .when(cut, |d| {
                        d.tooltip(crate::ui::activity::tooltip(label.clone()))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_list(&name, cx)))
                    .child(controls::check_box(ticked, cx))
                    .child(
                        div()
                            .size(px(9.0))
                            .flex_none()
                            .rounded(px(3.0))
                            .bg(swatch(ix)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label));
                crate::ui::focusable(row, &theme)
            });
        let body: AnyElement = if available.is_empty() {
            div()
                .text_size(theme.text.caption)
                .text_color(c.text_muted)
                .child(cx.t("entry-lists-none"))
                .into_any_element()
        } else {
            let rows = div()
                .id("entry-lists-scroll")
                .debug_selector(|| "entry-lists-scroll".into())
                .max_h(px(LIST_ROW * LIST_ROWS_SHOWN))
                .overflow_y_scroll()
                .track_scroll(&self.lists_scroll)
                .flex()
                .flex_col()
                .gap(px(2.0))
                // Room for the rows' focus rings inside the clip, and the
                // bar's lane on the right.
                .p(crate::ui::FOCUS_RING)
                .pr(scrollbar::LANE)
                .children(rows);
            scrollbar::scrollbar("entry-lists", &self.lists_scroll, rows).into_any_element()
        };
        div()
            .debug_selector(|| "entry-lists-section".into())
            .w(width)
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme.spacing.sm)
                    .child(controls::section_title(&cx.t("entry-section-lists"), cx))
                    .when_some(count, |d, n| {
                        d.child(
                            div()
                                .debug_selector(|| "entry-lists-count".into())
                                .text_size(theme.text.small)
                                .text_color(c.text_muted)
                                .child(n),
                        )
                    }),
            )
            .child(body)
    }

    fn visibility(&self, width: Pixels, cx: &mut Context<Self>) -> gpui::Div {
        let shown = self.draft.status.map_or(ListStatus::Planning, shown_status);
        let status = status_label(shown, self.request.tab, cx);
        let mut args = FluentArgs::new();
        args.set("status", status.to_string());
        div()
            .w(width)
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().pb(px(4.0)).child(controls::section_title(
                &cx.t("entry-section-visibility"),
                cx,
            )))
            .child(controls::switch_row(
                "entry-hide",
                cx.t("entry-hide"),
                cx.t_args("entry-hide-desc", &args),
                self.draft.hidden,
                true,
                cx,
                cx.listener(|this, _, _, cx| this.toggle_hidden(cx)),
            ))
            .child(controls::switch_row(
                "entry-private",
                cx.t("entry-private"),
                cx.t("entry-private-desc"),
                self.draft.private,
                true,
                cx,
                cx.listener(|this, _, _, cx| this.toggle_private(cx)),
            ))
    }

    fn notes(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let body = match &self.notes {
            Some(field) => div()
                .debug_selector(|| "entry-notes".into())
                .child(field.clone())
                .into_any_element(),
            None => div()
                .debug_selector(|| "entry-notes-locked".into())
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .p(theme.spacing.md)
                        .rounded(theme.radii.lg)
                        .border_1()
                        .border_color(c.border_strong)
                        .bg(c.background)
                        .text_size(theme.text.body)
                        .line_height(relative(theme.line.base))
                        .text_color(c.text_sub)
                        .whitespace_normal()
                        .child(self.draft.notes.clone()),
                )
                .child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(c.text_muted)
                        .child(cx.t("entry-notes-multiline")),
                )
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(controls::section_title(&cx.t("entry-section-notes"), cx))
            .child(body)
    }

    /// The editor's body, `inner` wide.
    fn editor(&self, inner: Pixels, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let two = inner >= px(TWO_COLUMNS_FROM);
        let gap_x = px(16.0);
        let cell_w = if two { (inner - gap_x) / 2.0 } else { inner };
        let manga = self.request.facts.manga || self.request.tab == MediaKind::Manga;
        let grid = || div().flex().flex_wrap().gap_x(gap_x).gap_y(px(12.0));
        let section = |title: SharedString, body: gpui::Div, cx: &App| {
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(controls::section_title(&title, cx))
                .child(body)
        };
        let progress = grid()
            .child(Self::cell(
                cx.t("entry-status"),
                cell_w,
                div().child(self.status.clone()),
                cx,
            ))
            .child(Self::cell(
                cx.t(if manga {
                    "entry-chapters"
                } else {
                    "entry-episodes"
                }),
                cell_w,
                self.stepper(Number::Progress, cx),
                cx,
            ))
            .when(manga, |g| {
                g.child(Self::cell(
                    cx.t("entry-volumes"),
                    cell_w,
                    self.stepper(Number::Volumes, cx),
                    cx,
                ))
            })
            .child(Self::cell(
                cx.t(if manga {
                    "entry-rereads"
                } else {
                    "entry-rewatches"
                }),
                cell_w,
                self.stepper(Number::Repeat, cx),
                cx,
            ))
            .child(Self::cell(
                cx.t("entry-score"),
                inner,
                div().child(self.score.clone()),
                cx,
            ));
        let dates = grid()
            .child(self.date(DateFieldKind::Start, cell_w, cx))
            .child(self.date(DateFieldKind::Finish, cell_w, cx));
        let bottom = grid()
            .gap_y(px(18.0))
            .child(self.lists(cell_w, window, cx))
            .child(self.visibility(cell_w, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(section(cx.t("entry-section-progress"), progress, cx))
            .child(section(cx.t("entry-section-dates"), dates, cx))
            .child(self.notes(cx))
            .child(bottom)
    }

    fn header(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let kind = cx.t(match self.request.tab {
            MediaKind::Anime => "media-anime",
            MediaKind::Manga => "media-manga",
        });
        let source = self
            .request
            .cover
            .as_ref()
            .map_or(cover::Art::Generated, cover::Art::Remote);
        let art = cover::art(
            &self.request.title,
            source,
            &self.images,
            false,
            theme.radii.sm,
            cx,
        );
        div()
            .flex_none()
            .px(px(22.0))
            .flex()
            .items_start()
            .gap(theme.spacing.md)
            .child(div().w(px(44.0)).h(px(66.0)).flex_none().child(art))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .debug_selector(|| "entry-dialog-title".into())
                            .text_size(theme.text.title)
                            .font_weight(theme.weights.bold)
                            .child(cx.t("entry-edit")),
                    )
                    .child(
                        div()
                            .text_size(theme.text.caption)
                            .text_color(c.text_muted)
                            .truncate()
                            .child(format!("{} · {kind}", self.request.title)),
                    ),
            )
            .child(
                icon_button(
                    "entry-dialog-close",
                    Icon::Close,
                    cx.t("entry-close"),
                    34.0,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
    }

    fn footer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let delete = crate::ui::focusable(
            div()
                .id("entry-delete")
                .debug_selector(|| "entry-delete".into())
                .h(theme.layout.control)
                .px(theme.spacing.md)
                .flex()
                .flex_none()
                .items_center()
                .gap(theme.spacing.sm)
                .rounded(theme.radii.lg)
                .text_size(theme.text.body)
                .font_weight(theme.weights.semibold)
                .text_color(c.error)
                .cursor_pointer()
                .hover(move |s| s.bg(c.error_fill))
                .on_click(cx.listener(|this, _, w, cx| this.ask_delete(w, cx)))
                .child(icon(Icon::Trash, 16.0, c.error))
                .child(cx.t("entry-delete")),
            &theme,
        );
        let can_save = !(self.start_bad || self.finish_bad);
        div()
            .flex_none()
            .mx(px(22.0))
            .pt(px(14.0))
            .border_t_1()
            .border_color(c.border)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .child(delete)
            .child(div().flex_1())
            .child(crate::ui::ghost_button(
                "entry-cancel",
                cx.t("dialog-cancel"),
                cx,
                cx.listener(|this, _, _, cx| this.cancel(cx)),
            ))
            .child(
                div()
                    .debug_selector(move || format!("entry-save:{can_save}"))
                    .when(!can_save, |d| d.opacity(controls::DISABLED))
                    .child(crate::ui::primary_button(
                        "entry-save",
                        cx.t("entry-save"),
                        cx,
                        cx.listener(|this, _, _, cx| this.save(cx)),
                    )),
            )
    }

    fn confirm(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let done = self.request.values.progress;
        let progress = match self.request.facts.total {
            Some(t) => format!("{done} / {t}"),
            None => done.to_string(),
        };
        let mut args = FluentArgs::new();
        args.set("title", self.request.title.clone());
        args.set("progress", progress);
        let keep = |id: &str| {
            div()
                .flex()
                .gap(theme.spacing.sm)
                .child(icon(Icon::Check, 15.0, c.success))
                .child(cx.t(id))
        };
        div()
            .debug_selector(|| "entry-delete-confirm".into())
            .px(px(22.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .line_height(relative(1.3))
                    .child(cx.t_args("entry-delete-title", &args)),
            )
            .child(
                div()
                    .text_size(theme.text.body)
                    .line_height(relative(theme.line.base))
                    .text_color(c.text_sub)
                    .child(cx.t_args("entry-delete-body", &args)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .text_size(theme.text.caption)
                    .text_color(c.text_muted)
                    .child(keep("entry-delete-keeps-favourite"))
                    .child(keep("entry-delete-keeps-files"))
                    .child(keep("entry-delete-offline")),
            )
            .child(
                div()
                    .pt(px(6.0))
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(crate::ui::ghost_button(
                        "entry-delete-keep",
                        cx.t("dialog-cancel"),
                        cx,
                        cx.listener(|this, _, w, cx| this.keep(w, cx)),
                    ))
                    .child(crate::ui::focusable(
                        div()
                            .id("entry-delete-yes")
                            .debug_selector(|| "entry-delete-yes".into())
                            .h(theme.layout.control)
                            .px(theme.spacing.lg)
                            .flex()
                            .flex_none()
                            .items_center()
                            .rounded(theme.radii.lg)
                            .bg(c.error)
                            .text_size(theme.text.body)
                            .font_weight(theme.weights.bold)
                            .text_color(c.background)
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx)))
                            .child(cx.t("entry-delete-confirm")),
                        &theme,
                    )),
            )
    }
}

/// Which date a "Today" fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateFieldKind {
    /// The start date.
    Start,
    /// The finish date.
    Finish,
}

/// The dialog's width in a window `viewport` wide: the design's 640 px,
/// less in a narrow window, with the backdrop's padding each side.
#[must_use]
pub fn dialog_width(viewport: Pixels, pad: Pixels, max: f32) -> Pixels {
    (viewport - pad * 2.0).min(px(max)).max(px(0.0))
}

impl Render for EntryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let pad = theme.layout.page_pad.0;
        let confirming = self.step == Step::ConfirmDelete;
        let width = dialog_width(
            viewport.width,
            pad,
            if confirming { CONFIRM_MAX } else { DIALOG_MAX },
        );
        let tall = (viewport.height - pad * 2.0).max(px(240.0));
        let inner = width - px(22.0 * 2.0 + 2.0);
        let base = crate::ui::focus_trap(div().id("entry-dialog"), &self.trap)
            .debug_selector(|| "entry-dialog".into())
            .key_context("EntryDialog")
            .on_key_down(cx.listener(Self::key_down))
            .w(width)
            .max_h(tall)
            .flex()
            .flex_col()
            .gap(px(18.0))
            .py(px(22.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .border_1()
            .border_color(c.border_strong)
            .shadow(theme.shadows.dialog.clone())
            .overflow_hidden()
            .occlude();
        if confirming {
            return base.child(self.confirm(cx));
        }
        let editor = self.editor(inner, window, cx);
        let body = smooth_scroll(
            &self.scroll,
            div()
                .id("entry-dialog-body")
                .debug_selector(|| "entry-dialog-body".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(self.scroll.handle())
                .px(px(22.0))
                .child(editor),
        );
        let body = scrollbar::scrollbar("entry-dialog-body", self.scroll.handle(), body);
        base.child(self.header(cx))
            .child(body)
            .child(self.footer(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use domain::{entry::FormatScore, tracker::ListStatus as Dom};
    use gpui::{Bounds, Modifiers, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::ui::entry::header::tests::many_lists;

    /// The dialog over the screen, as the root shows its dialogs: on the
    /// backdrop, centred, with the page padding around it.
    struct Backdrop {
        focus: FocusHandle,
        dialog: Entity<EntryDialog>,
    }

    impl Render for Backdrop {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::get(cx);
            crate::ui::with_focus_keys(div().track_focus(&self.focus))
                .size_full()
                .relative()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(theme.layout.page_pad.0)
                        .child(self.dialog.clone()),
                )
        }
    }

    fn request(lists: Vec<String>, ticked: usize, tab: MediaKind) -> EditRequest {
        let manga = tab == MediaKind::Manga;
        let values = EntryValues {
            status: Some(Dom::Current),
            progress: 7,
            score: FormatScore::new(ScoreFormat::Point10Decimal, 85),
            lists: lists.iter().take(ticked).cloned().collect(),
            notes: "Skip the recap episode 13.".into(),
            ..EntryValues::default()
        };
        EditRequest {
            title: "Lantern Road".into(),
            tab,
            cover: None,
            values,
            facts: WorkFacts {
                total: Some(24),
                volumes: manga.then_some(14),
                manga,
            },
            format: Some(ScoreFormat::Point10Decimal),
            available: lists,
        }
    }

    type Events = Rc<RefCell<Vec<EntryDialogEvent>>>;

    fn open(
        req: EditRequest,
        w: f32,
        h: f32,
        cx: &mut TestAppContext,
    ) -> (Entity<EntryDialog>, Events, &mut VisualTestContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (host, cx) = cx.add_window_view(move |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let dialog = cx.new(|cx| EntryDialog::new(req, images, window, cx));
            Backdrop { focus, dialog }
        });
        cx.simulate_resize(size(px(w), px(h)));
        let dialog = host.read_with(cx, |h, _| h.dialog.clone());
        let seen: Events = Rc::default();
        let sink = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&dialog, move |_, e: &EntryDialogEvent, _| {
                sink.borrow_mut().push(e.clone());
            })
            .detach();
        });
        cx.run_until_parked();
        draw(cx);
        (dialog, seen, cx)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
        let s: &'static str = Box::leak(selector.to_owned().into_boxed_str());
        cx.debug_bounds(s)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn click(cx: &mut VisualTestContext, selector: &str) {
        let b = bounds(cx, selector);
        cx.simulate_click(b.center(), Modifiers::none());
        draw(cx);
    }

    fn within(inner: Bounds<Pixels>, outer: Bounds<Pixels>, what: &str) {
        let e = px(0.5);
        assert!(
            inner.left() >= outer.left() - e
                && inner.right() <= outer.right() + e
                && inner.top() >= outer.top() - e
                && inner.bottom() <= outer.bottom() + e,
            "{what}: {inner:?} outside {outer:?}"
        );
    }

    #[gpui::test]
    fn at_the_minimum_window_the_dialog_fits_and_save_is_in_reach(cx: &mut TestAppContext) {
        let req = request(many_lists(), 3, MediaKind::Manga);
        let (_, _, cx) = open(req, 880.0, 600.0, cx);
        let window = Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(880.0), px(600.0)));
        let dialog = bounds(cx, "entry-dialog");
        within(dialog, window, "the dialog");
        assert!(dialog.size.width <= px(DIALOG_MAX) + px(0.5));
        within(bounds(cx, "entry-save:true"), dialog, "Save");
        within(bounds(cx, "entry-delete"), dialog, "Delete");
        within(bounds(cx, "entry-dialog-title"), dialog, "the title");
        // The body scrolls between them; what it holds stays inside its
        // width.
        let body = bounds(cx, "entry-dialog-body");
        within(body, dialog, "the body");
        let lists = bounds(cx, "entry-lists-section");
        assert!(
            lists.right() <= body.right() + px(0.5),
            "{lists:?} {body:?}"
        );
    }

    #[gpui::test]
    fn on_a_wide_window_the_dialog_is_640_and_centred(cx: &mut TestAppContext) {
        let (_, _, cx) = open(
            request(many_lists(), 3, MediaKind::Anime),
            2560.0,
            1440.0,
            cx,
        );
        let dialog = bounds(cx, "entry-dialog");
        assert!(
            (dialog.size.width - px(DIALOG_MAX)).abs() < px(0.5),
            "{dialog:?}"
        );
        let margins = (dialog.left(), px(2560.0) - dialog.right());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        // Two columns: the lists beside the switches.
        let lists = bounds(cx, "entry-lists-section");
        let hide = bounds(cx, "entry-hide:false");
        assert!(hide.left() > lists.right(), "{lists:?} {hide:?}");
    }

    #[gpui::test]
    fn thirty_long_lists_scroll_in_their_own_box(cx: &mut TestAppContext) {
        let (dialog, _, cx) = open(
            request(many_lists(), 30, MediaKind::Anime),
            1280.0,
            900.0,
            cx,
        );
        let scroll = bounds(cx, "entry-lists-scroll");
        let most = px(LIST_ROW * LIST_ROWS_SHOWN) + px(0.5);
        assert!(scroll.size.height <= most, "{scroll:?}");
        // Thirty rows do not fit in it: it scrolls.
        let max = dialog.read_with(cx, |d, _| d.lists_scroll.max_offset());
        assert!(max.y > px(LIST_ROW * 20.0), "{max:?}");
        // With the app's scrollbar, inside the box.
        draw(cx);
        let bar = bounds(cx, "entry-lists-scrollbar");
        within(bar, scroll, "the lists' bar");
        assert!(cx.debug_bounds("entry-lists-count").is_some());
        // A long name is cut, not widening its row.
        let section = bounds(cx, "entry-lists-section");
        let row = bounds(cx, "entry-list-6:true");
        assert!(
            row.right() <= section.right() + px(0.5),
            "{row:?} {section:?}"
        );
        // The switches stay where they were: beside the lists.
        let hide = bounds(cx, "entry-hide:false");
        assert!(hide.top() < scroll.bottom(), "{hide:?} {scroll:?}");
    }

    #[gpui::test]
    fn space_on_a_list_row_ticks_it(cx: &mut TestAppContext) {
        let (dialog, _, cx) = open(
            request(many_lists(), 0, MediaKind::Anime),
            1280.0,
            900.0,
            cx,
        );
        // Walk the tab order, pressing Space on each stop, until a list
        // row takes it.
        let mut found = false;
        for _ in 0..40 {
            cx.simulate_keystrokes("tab");
            draw(cx);
            cx.simulate_keystrokes("space");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("space").unwrap(),
            });
            draw(cx);
            if !dialog.read_with(cx, |d, _| d.draft.lists.is_empty()) {
                found = true;
                break;
            }
        }
        assert!(found, "no list row took Space");
        assert_eq!(
            dialog.read_with(cx, |d, _| d.draft.lists.iter().cloned().collect::<Vec<_>>()),
            ["———☆☆———"]
        );
    }

    #[gpui::test]
    fn save_sends_the_edits_and_cancel_sends_nothing(cx: &mut TestAppContext) {
        let lists = many_lists();
        let (dialog, seen, cx) = open(
            request(lists.clone(), 0, MediaKind::Anime),
            1280.0,
            900.0,
            cx,
        );
        click(cx, "entry-cancel");
        assert_eq!(*seen.borrow(), [EntryDialogEvent::Close]);
        click(cx, "entry-list-1:false");
        click(cx, "entry-hide:false");
        click(cx, "entry-dialog-progress-plus");
        click(cx, "entry-save:true");
        let sent = seen.borrow().last().cloned();
        let Some(EntryDialogEvent::Save(changes)) = sent else {
            panic!("{sent:?}");
        };
        // One change per field touched, nothing else.
        assert_eq!(
            changes,
            [
                EntryChange::Progress(8),
                EntryChange::Hidden(true),
                EntryChange::List {
                    name: lists[1].clone(),
                    member: true
                },
            ]
        );
        let _ = dialog;
    }

    #[gpui::test]
    fn nothing_changed_save_only_closes(cx: &mut TestAppContext) {
        let (_, seen, cx) = open(request(Vec::new(), 0, MediaKind::Anime), 1280.0, 900.0, cx);
        click(cx, "entry-save:true");
        assert_eq!(*seen.borrow(), [EntryDialogEvent::Close]);
    }

    #[gpui::test]
    fn completed_fills_the_finish_date(cx: &mut TestAppContext) {
        let (dialog, _, cx) = open(request(Vec::new(), 0, MediaKind::Anime), 1280.0, 900.0, cx);
        dialog.update(cx, |d, cx| d.set_status(ListStatus::Completed, cx));
        let [progress, _, _, _, finish] = dialog.read_with(cx, |d, _| d.fields().map(Clone::clone));
        // The services' side effects, and only those: the progress stays.
        assert_eq!(progress.read_with(cx, |f, _| f.text().to_owned()), "7");
        assert_eq!(
            finish.read_with(cx, |f, _| f.text().to_owned()),
            date_text(today())
        );
        assert_eq!(
            dialog.read_with(cx, |d, _| d.draft.status),
            Some(Dom::Completed)
        );
    }

    #[gpui::test]
    fn a_date_that_is_not_one_holds_save_back(cx: &mut TestAppContext) {
        let (dialog, seen, cx) = open(request(Vec::new(), 0, MediaKind::Anime), 1280.0, 900.0, cx);
        let start = dialog.read_with(cx, |d, _| d.fields()[3].clone());
        cx.update(|w, cx| w.focus(&gpui::Focusable::focus_handle(start.read(cx), cx), cx));
        start.update(cx, TextField::clear);
        cx.simulate_input("2026-02-30");
        draw(cx);
        assert!(cx.debug_bounds("entry-start-invalid").is_some());
        click(cx, "entry-save:false");
        assert!(seen.borrow().is_empty());
        // Today mends it.
        click(cx, "entry-start-today");
        assert!(cx.debug_bounds("entry-start-invalid").is_none());
        assert_eq!(dialog.read_with(cx, |d, _| d.draft.started), today());
    }

    #[gpui::test]
    fn delete_asks_first(cx: &mut TestAppContext) {
        let req = request(Vec::new(), 0, MediaKind::Anime);
        let (dialog, seen, cx) = open(req, 880.0, 600.0, cx);
        click(cx, "entry-dialog-progress-plus");
        click(cx, "entry-delete");
        assert!(dialog.read_with(cx, |d, _| d.confirming()));
        let confirm = bounds(cx, "entry-delete-confirm");
        within(confirm, bounds(cx, "entry-dialog"), "the question");
        // Escape goes back to the editor, not out of the dialog.
        cx.simulate_keystrokes("escape");
        assert!(!dialog.read_with(cx, |d, _| d.confirming()));
        assert!(seen.borrow().is_empty());
        click(cx, "entry-delete");
        click(cx, "entry-delete-yes");
        assert_eq!(*seen.borrow(), [EntryDialogEvent::Delete]);
    }

    #[gpui::test]
    fn notes_with_line_breaks_are_shown_not_edited(cx: &mut TestAppContext) {
        let mut req = request(Vec::new(), 0, MediaKind::Anime);
        req.values.notes = "One\nTwo".into();
        let (_, seen, cx) = open(req, 1280.0, 900.0, cx);
        assert!(cx.debug_bounds("entry-notes-locked").is_some());
        assert!(cx.debug_bounds("entry-notes").is_none());
        click(cx, "entry-save:true");
        assert_eq!(*seen.borrow(), [EntryDialogEvent::Close]);
    }

    #[gpui::test]
    fn tab_stays_inside_the_dialog(cx: &mut TestAppContext) {
        let (dialog, _, cx) = open(request(many_lists(), 2, MediaKind::Manga), 880.0, 600.0, cx);
        let trap = dialog.read_with(cx, |d, _| d.trap().clone());
        for _ in 0..60 {
            cx.simulate_keystrokes("tab");
            assert!(cx.update(|w, cx| trap.contains_focused(w, cx)));
        }
    }

    #[gpui::test]
    fn the_score_waits_for_the_accounts_format(cx: &mut TestAppContext) {
        let mut req = request(Vec::new(), 0, MediaKind::Anime);
        req.format = None;
        let (dialog, _, cx) = open(req, 1280.0, 900.0, cx);
        let score = dialog.read_with(cx, |d, _| d.score.clone());
        score.update(cx, |e, cx| e.set(None, cx));
        assert!(dialog.read_with(cx, |d, _| d.draft.score.is_some()));
    }

    #[gpui::test]
    fn progress_past_the_end_is_held_there(cx: &mut TestAppContext) {
        let (dialog, _, cx) = open(request(Vec::new(), 0, MediaKind::Anime), 1280.0, 900.0, cx);
        let progress = dialog.read_with(cx, |d, _| d.fields()[0].clone());
        cx.update(|w, cx| w.focus(&gpui::Focusable::focus_handle(progress.read(cx), cx), cx));
        progress.update(cx, TextField::clear);
        cx.simulate_input("99");
        assert_eq!(dialog.read_with(cx, |d, _| d.draft.progress), 24);
        assert_eq!(
            dialog.read_with(cx, |d, _| d.draft.status),
            Some(Dom::Completed)
        );
    }
}
