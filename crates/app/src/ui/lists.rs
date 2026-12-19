// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The list dialog: "New list" and "Add to list". Every change goes
//! through the tracker crate's list editor, and nothing is sent before
//! the user has seen the dry run: the exact changes, as the tracker would
//! receive them, behind a confirm button. The editor then checks the
//! account and backs the lists up before it writes.

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use tracker::{
    Error, MAX_LIST_NAME, MediaKind, PlannedMutation, RemoteId, UserId, valid_list_name,
};

use super::{
    ghost_button,
    icons::{Icon, icon},
    input::{FieldEvent, TextField},
    primary_button,
};
use crate::{
    i18n::Translate,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Services,
        sync::{ListEdit, ListError},
    },
    theme::Theme,
};

/// Asks the root to open the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenListDialog {
    /// Make a new list of this kind.
    Create(MediaKind),
    /// Add a work to one of the user's lists.
    AddTo {
        /// Anime or manga.
        kind: MediaKind,
        /// The work on the tracker.
        media: RemoteId,
        /// The lists it is in now.
        current: Vec<String>,
        /// The user's lists of this kind.
        available: Vec<String>,
    },
}

/// What the dialog tells the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogEvent {
    /// Close it; nothing more to do.
    Close,
    /// A list was made.
    Created {
        /// Its kind.
        kind: MediaKind,
        /// Its name.
        name: String,
    },
}

#[derive(Debug, Clone)]
enum Step {
    /// Typing a name.
    Edit,
    /// Picking a list to add the work to.
    Pick,
    /// Asking for the dry run.
    Checking,
    /// Showing what would be sent.
    Review(ListEdit, Vec<PlannedMutation>),
    /// Sending it.
    Applying,
    /// It did not happen.
    Failed(SharedString),
}

/// The dialog.
pub struct ListDialog {
    services: Entity<Services>,
    /// The account of the lists the dialog was opened on.
    owner: Option<UserId>,
    request: OpenListDialog,
    step: Step,
    field: Option<Entity<TextField>>,
    hint: Option<SharedString>,
    task: Option<Task<()>>,
    scroll: SmoothScrollHandle,
    /// Tracked by the dialog's box: Tab stays inside it.
    trap: gpui::FocusHandle,
}

impl EventEmitter<DialogEvent> for ListDialog {}

/// What a list error means to the user.
pub fn error_text(e: &ListError, cx: &gpui::App) -> SharedString {
    let id = match e {
        ListError::SignedOut => "list-error-signed-out",
        ListError::Changed => "list-error-changed",
        ListError::Tracker(e) if e.needs_login() => "list-error-expired",
        ListError::Tracker(e) if e.is_transient() => "list-error-offline",
        ListError::Tracker(Error::Conflict(_)) => "list-error-exists",
        ListError::Tracker(Error::Invalid(_)) => "list-error-invalid-name",
        ListError::Tracker(Error::Backup(_)) => "list-error-backup",
        ListError::Tracker(Error::WrongAccount { .. }) => "list-error-account",
        ListError::Tracker(Error::UnexpectedChange(_) | Error::NameAltered { .. }) => {
            "list-error-unexpected"
        }
        ListError::Tracker(other) => {
            let mut args = FluentArgs::new();
            args.set("detail", other.to_string());
            return cx.t_args("list-error-other", &args);
        }
    };
    cx.t(id)
}

/// `s` with every character that shows nothing or reorders text written
/// as `\u{…}`: invisible and bidirectional characters, joiners and
/// selectors, and control characters other than the line break. The dry
/// run shows exactly what would be sent, so none of it may hide.
#[must_use]
pub fn escape_hidden(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let hidden = tracker::text::is_invisible(c)
            || tracker::text::is_modifier(c)
            || (c.is_control() && c != '\n');
        if hidden {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// How custom list names are shown, in order: cleaned of hidden
/// characters, a placeholder for a name that shows nothing, and " (2)",
/// " (3)" and so on for a label already shown. Only for display: the
/// names as read are what goes back to the tracker.
pub fn list_labels(names: &[String], cx: &gpui::App) -> Vec<SharedString> {
    // Every label given out so far, numbered ones included, so a number
    // never repeats a label another list already has.
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    names
        .iter()
        .map(|name| {
            let mut base = tracker::text::list_label(name);
            if tracker::text::looks_blank(&base) {
                base = cx.t("list-untitled").to_string();
            }
            let mut label = base.clone();
            let mut n = 1;
            while used.contains(&label) {
                n += 1;
                label = format!("{base} ({n})");
            }
            used.insert(label.clone());
            label.into()
        })
        .collect()
}

/// The label of `name` among `names`, as [`list_labels`] shows it; for a
/// name not among them, its label alone.
pub fn list_label_in(names: &[String], name: &str, cx: &gpui::App) -> SharedString {
    match names.iter().position(|n| n == name) {
        Some(ix) => list_labels(names, cx).swap_remove(ix),
        None => list_labels(&[name.to_owned()], cx).swap_remove(0),
    }
}

/// The positions in `available` of the lists a work is not in yet. The
/// position, not the place among the free ones, picks the swatch, so a
/// list keeps the colour the library and the work page give it.
fn free_lists<'a>(
    available: &'a [String],
    current: &'a [String],
) -> impl Iterator<Item = usize> + 'a {
    available
        .iter()
        .enumerate()
        .filter(move |(_, n)| !current.contains(n))
        .map(|(ix, _)| ix)
}

impl ListDialog {
    /// A dialog for `request`.
    pub fn new(
        services: Entity<Services>,
        request: OpenListDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (step, field) = match request {
            OpenListDialog::Create(_) => {
                let field =
                    cx.new(|cx| TextField::new(cx.t("list-name-placeholder"), MAX_LIST_NAME, cx));
                cx.subscribe(&field, |this, _, event, cx| match event {
                    FieldEvent::Submit => this.check_name(cx),
                    FieldEvent::Cancel => cx.emit(DialogEvent::Close),
                    FieldEvent::Changed => {
                        this.hint = None;
                        cx.notify();
                    }
                })
                .detach();
                let handle = gpui::Focusable::focus_handle(field.read(cx), cx);
                window.focus(&handle, cx);
                (Step::Edit, Some(field))
            }
            OpenListDialog::AddTo { .. } => (Step::Pick, None),
        };
        let owner = services.read(cx).remote().owner;
        let trap = cx.focus_handle();
        super::hold_focus(&trap, cx);
        Self {
            services,
            owner,
            request,
            step,
            field,
            hint: None,
            task: None,
            scroll: SmoothScrollHandle::new(),
            trap,
        }
    }

    /// The field, for tests.
    #[must_use]
    pub fn field(&self) -> Option<&Entity<TextField>> {
        self.field.as_ref()
    }

    /// Whether the dry run is on screen.
    #[must_use]
    pub fn reviewing(&self) -> Option<&[PlannedMutation]> {
        match &self.step {
            Step::Review(_, m) => Some(m),
            _ => None,
        }
    }

    /// The failure shown, if any.
    #[must_use]
    pub fn failure(&self) -> Option<&SharedString> {
        match &self.step {
            Step::Failed(m) => Some(m),
            _ => None,
        }
    }

    /// Checks the typed name, then asks for the dry run.
    pub fn check_name(&mut self, cx: &mut Context<Self>) {
        let (OpenListDialog::Create(kind), Some(field)) = (&self.request, &self.field) else {
            return;
        };
        let name = field.read(cx).text().to_owned();
        if valid_list_name(&name).is_none() {
            self.hint = Some(cx.t("list-error-invalid-name"));
            cx.notify();
            return;
        }
        let edit = ListEdit::Create { kind: *kind, name };
        self.plan(edit, cx);
    }

    /// Picks `list` to add the work to, then asks for the dry run.
    pub fn pick(&mut self, list: &str, cx: &mut Context<Self>) {
        let OpenListDialog::AddTo { kind, media, .. } = &self.request else {
            return;
        };
        let edit = ListEdit::Add {
            kind: *kind,
            media: *media,
            list: list.to_owned(),
        };
        self.plan(edit, cx);
    }

    fn plan(&mut self, edit: ListEdit, cx: &mut Context<Self>) {
        let reply = self
            .owner
            .and_then(|owner| self.services.read(cx).plan_list(edit.clone(), owner));
        let Some(reply) = reply else {
            self.step = Step::Failed(cx.t("list-error-signed-out"));
            cx.notify();
            return;
        };
        self.step = Step::Checking;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = reply.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.step = match result {
                    Ok(Ok(planned)) => Step::Review(edit, planned),
                    Ok(Err(e)) => Step::Failed(error_text(&e, cx)),
                    Err(_) => Step::Failed(cx.t("list-error-signed-out")),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Sends the reviewed change.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let (Step::Review(edit, reviewed), Some(owner)) = (&self.step, self.owner) else {
            return;
        };
        let (edit, reviewed) = (edit.clone(), reviewed.clone());
        let Some(reply) = self
            .services
            .read(cx)
            .apply_list(edit.clone(), owner, reviewed)
        else {
            return;
        };
        self.step = Step::Applying;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = reply.recv().await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(())) => cx.emit(match edit {
                    ListEdit::Create { kind, name } => DialogEvent::Created { kind, name },
                    _ => DialogEvent::Close,
                }),
                Ok(Err(e)) => {
                    this.step = Step::Failed(error_text(&e, cx));
                    cx.notify();
                }
                Err(_) => {
                    this.step = Step::Failed(cx.t("list-error-signed-out"));
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.step = match self.request {
            OpenListDialog::Create(_) => Step::Edit,
            OpenListDialog::AddTo { .. } => Step::Pick,
        };
        cx.notify();
    }

    #[allow(clippy::too_many_lines)] // One arm per step, each a small tree.
    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let note = |text: SharedString| {
            div()
                .text_size(theme.text.caption)
                .line_height(gpui::relative(theme.line.base))
                .text_color(c.text_muted)
                .child(text)
        };
        match &self.step {
            Step::Edit => div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(note(cx.t("list-name-note")))
                .when_some(self.field.clone(), gpui::ParentElement::child)
                .when_some(self.hint.clone(), |d, h| {
                    d.child(
                        div()
                            .debug_selector(|| "list-hint".into())
                            .flex()
                            .items_center()
                            .gap(theme.spacing.sm)
                            .text_size(theme.text.caption)
                            .text_color(c.error)
                            .child(icon(Icon::Alert, 16.0, c.error))
                            .child(h),
                    )
                })
                .into_any_element(),
            Step::Pick => {
                let OpenListDialog::AddTo {
                    current, available, ..
                } = &self.request
                else {
                    return div().into_any_element();
                };
                let labels = list_labels(available, cx);
                let free: Vec<_> = free_lists(available, current)
                    .map(|ix| (ix, available[ix].clone(), labels[ix].clone()))
                    .collect();
                if free.is_empty() {
                    return note(cx.t("list-pick-none")).into_any_element();
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(note(cx.t("list-pick-note")))
                    .children(free.into_iter().map(|(i, name, label)| {
                        div()
                            .id(("pick", i))
                            .min_h(px(40.0))
                            .px(theme.spacing.md)
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .rounded(px(8.0))
                            .text_color(c.text_sub)
                            .hover(move |s| s.bg(c.surface_raised))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.pick(&name, cx)))
                            .child(
                                div()
                                    .size(px(9.0))
                                    .rounded(px(3.0))
                                    .bg(super::library::swatch(i)),
                            )
                            .child(label)
                    }))
                    .into_any_element()
            }
            Step::Checking | Step::Applying => div()
                .flex()
                .items_center()
                .gap(theme.spacing.md)
                .child(super::login::spinner(cx))
                .child(note(cx.t(if matches!(self.step, Step::Checking) {
                    "list-checking"
                } else {
                    "list-applying"
                })))
                .into_any_element(),
            Step::Review(_, planned) => div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(note(cx.t("list-review-note")))
                .children(planned.iter().map(|m| {
                    let vars = escape_hidden(
                        &serde_json::to_string_pretty(&m.variables).unwrap_or_default(),
                    );
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.xs)
                        .p(theme.spacing.md)
                        .rounded(theme.radii.lg)
                        .bg(c.background)
                        .border_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(theme.text.small)
                                .child(m.operation.clone()),
                        )
                        .child(
                            div()
                                .font_family("monospace")
                                .text_size(theme.text.small)
                                .text_color(c.text_sub)
                                .whitespace_normal()
                                .child(vars),
                        )
                }))
                .child(note(cx.t("list-review-backup")))
                .into_any_element(),
            Step::Failed(msg) => div()
                .debug_selector(|| "list-failed".into())
                .flex()
                .gap(theme.spacing.md)
                .p(theme.spacing.md)
                .rounded(theme.radii.lg)
                .bg(c.error_fill)
                .border_1()
                .border_color(c.error_border)
                .text_size(theme.text.body)
                .line_height(gpui::relative(theme.line.base))
                .text_color(c.error)
                .child(div().pt(px(2.0)).child(icon(Icon::Alert, 18.0, c.error)))
                .child(div().flex_1().min_w_0().child(msg.clone()))
                .into_any_element(),
        }
    }
}

impl ListDialog {
    /// The handle the dialog's box tracks, for focus tests.
    #[cfg(test)]
    pub(crate) fn trap(&self) -> &gpui::FocusHandle {
        &self.trap
    }
}

/// The widest the dialog gets, as the prototype's `min(420px, 92vw)`
/// with room for the review.
pub const DIALOG_MAX: gpui::Pixels = px(440.0);

impl Render for ListDialog {
    #[allow(clippy::too_many_lines)] // The title, the body and the actions per step.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let title = cx.t(match self.request {
            OpenListDialog::Create(_) => "list-new-title",
            OpenListDialog::AddTo { .. } => "list-add-title",
        });
        let body = self.body(cx);
        let cancel = ghost_button(
            "dialog-cancel",
            cx.t("dialog-cancel"),
            cx,
            cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Close)),
        );
        let actions = match &self.step {
            Step::Edit => Some(
                primary_button(
                    "dialog-next",
                    cx.t("list-check"),
                    cx,
                    cx.listener(|this, _, _, cx| this.check_name(cx)),
                )
                .into_any_element(),
            ),
            Step::Review(..) => Some(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(ghost_button(
                        "dialog-back",
                        cx.t("dialog-back"),
                        cx,
                        cx.listener(|this, _, _, cx| this.back(cx)),
                    ))
                    .child(primary_button(
                        "dialog-confirm",
                        cx.t("list-confirm"),
                        cx,
                        cx.listener(|this, _, _, cx| this.confirm(cx)),
                    ))
                    .into_any_element(),
            ),
            Step::Failed(_) => Some(
                ghost_button(
                    "dialog-back",
                    cx.t("dialog-back"),
                    cx,
                    cx.listener(|this, _, _, cx| this.back(cx)),
                )
                .into_any_element(),
            ),
            _ => None,
        };
        // The title and the actions stay put; only the body scrolls, so
        // Confirm is always in reach.
        let tall = (window.viewport_size().height - px(80.0)).max(px(240.0));
        let body = smooth_scroll(
            &self.scroll,
            div()
                .id("list-dialog-body")
                .debug_selector(|| "list-dialog-body".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(self.scroll.handle())
                .px(px(22.0))
                .child(body),
        );
        let body = super::scrollbar::scrollbar("list-dialog-body", self.scroll.handle(), body);
        super::focus_trap(div().id("list-dialog"), &self.trap)
            .debug_selector(|| "list-dialog".into())
            .w_full()
            .max_w(DIALOG_MAX)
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
                    .debug_selector(|| "list-dialog-title".into())
                    .flex_none()
                    .px(px(22.0))
                    .text_size(theme.text.title)
                    .font_weight(theme.weights.bold)
                    .child(title),
            )
            .child(body)
            .child(
                div()
                    .flex_none()
                    .px(px(22.0))
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(theme.spacing.sm)
                    .child(cancel)
                    .children(actions),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use tracker::fake::FakeWrite;

    use super::*;

    use crate::services::{Config, session::Fixed, sync::tests as fixtures};

    #[test]
    fn a_free_list_keeps_its_position_for_its_colour() {
        let available: Vec<String> = ["Weekend", "Comfort", "Classics"]
            .map(String::from)
            .to_vec();
        let current = vec!["Weekend".to_owned()];
        // Comfort is second in the library, so it keeps the second swatch
        // even though it is the first list left to pick.
        assert_eq!(free_lists(&available, &current).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(free_lists(&available, &[]).count(), 3);
    }

    #[gpui::test]
    fn adding_to_a_list_shows_the_new_set_and_sends_it_only_on_confirm(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let f = fixtures::fixture();
        let fake = f.fake.clone();
        let config = Config {
            store: Some(f.store.clone()),
            tracker: Some(fake.clone()),
            tokens: Box::new(Fixed(Some(fixtures::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        let request = OpenListDialog::AddTo {
            kind: MediaKind::Manga,
            media: RemoteId(10),
            current: Vec::new(),
            available: vec!["Weekend reads".into()],
        };
        let (dialog, cx) =
            cx.add_window_view(|window, cx| ListDialog::new(services.clone(), request, window, cx));
        cx.run_until_parked();
        dialog.update(cx, |d, cx| d.pick("Weekend reads", cx));
        assert_eq!(worker.pump(), 1);
        cx.run_until_parked();
        dialog.read_with(cx, |d, _| {
            let planned = d.reviewing().expect("the dry run is shown");
            assert_eq!(planned.len(), 1);
        });
        assert_eq!(fake.writes(), Vec::<FakeWrite>::new());
        dialog.update(cx, ListDialog::confirm);
        assert_eq!(worker.pump(), 1);
        cx.run_until_parked();
        assert_eq!(
            fake.writes(),
            [FakeWrite::SetEntryLists {
                kind: MediaKind::Manga,
                media: RemoteId(10),
                lists: vec!["Weekend reads".into()],
            }]
        );
    }

    #[gpui::test]
    fn tab_never_leaves_the_dialog(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        cx.update(|cx| cx.bind_keys(crate::ui::focus_key_bindings()));
        let services = cx.new(|_| Services::detached());
        let request = OpenListDialog::AddTo {
            kind: MediaKind::Manga,
            media: RemoteId(10),
            current: Vec::new(),
            available: vec!["Weekend reads".into()],
        };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let modal = cx.new(|cx| ListDialog::new(services.clone(), request, window, cx));
            crate::ui::testing::Host {
                focus,
                modal: modal.into(),
            }
        });
        cx.run_until_parked();
        let dialog = host.read_with(cx, |h, _| h.modal.clone().downcast::<ListDialog>().unwrap());
        let trap = dialog.read_with(cx, |d, _| d.trap.clone());
        for keys in [
            "tab",
            "tab",
            "tab",
            "shift-tab",
            "shift-tab",
            "shift-tab",
            "shift-tab",
        ] {
            cx.simulate_keystrokes(keys);
            assert!(
                cx.update(
                    |window, cx| trap.contains_focused(window, cx) && !trap.is_focused(window)
                ),
                "{keys} left the dialog, or landed on its box and not a control"
            );
        }
    }

    #[gpui::test]
    fn a_press_on_the_dialogs_background_keeps_focus_on_its_field(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let (host, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            let modal = cx.new(|cx| {
                ListDialog::new(
                    services.clone(),
                    OpenListDialog::Create(MediaKind::Anime),
                    window,
                    cx,
                )
            });
            crate::ui::testing::Host {
                focus,
                modal: modal.into(),
            }
        });
        cx.run_until_parked();
        let dialog = host.read_with(cx, |h, _| h.modal.clone().downcast::<ListDialog>().unwrap());
        let field = dialog.read_with(cx, |d, cx| {
            gpui::Focusable::focus_handle(d.field.as_ref().unwrap().read(cx), cx)
        });
        assert!(cx.update(|window, _| field.is_focused(window)));
        let title = cx.debug_bounds("list-dialog-title").expect("drawn");
        cx.simulate_click(title.center(), gpui::Modifiers::none());
        assert!(
            cx.update(|window, _| field.is_focused(window)),
            "the press did not take focus to the dialog's box"
        );
    }

    /// The dialog over a backdrop as the root draws it.
    struct Backdrop(Entity<ListDialog>);

    impl Render for Backdrop {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .child(self.0.clone())
        }
    }

    #[gpui::test]
    fn a_long_review_scrolls_and_its_buttons_stay_in_the_dialog(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let (host, cx) = cx.add_window_view(|window, cx| {
            Backdrop(cx.new(|cx| {
                ListDialog::new(
                    services.clone(),
                    OpenListDialog::Create(MediaKind::Anime),
                    window,
                    cx,
                )
            }))
        });
        cx.simulate_resize(gpui::size(px(880.0), px(600.0)));
        // A review far taller than the window.
        let planned: Vec<PlannedMutation> = (0..20)
            .map(|n| PlannedMutation {
                operation: format!("SaveList{n}"),
                document: String::new(),
                variables: serde_json::json!({ "name": format!("Shelf {n}"), "kind": "ANIME" }),
            })
            .collect();
        let dialog = host.read_with(cx, |h, _| h.0.clone());
        dialog.update(cx, |d, cx| {
            d.step = Step::Review(
                ListEdit::Create {
                    kind: MediaKind::Anime,
                    name: "Shelf".into(),
                },
                planned,
            );
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let frame = cx.debug_bounds("list-dialog").expect("drawn");
        let body = cx.debug_bounds("list-dialog-body").expect("drawn");
        let confirm = cx.debug_bounds("dialog-confirm").expect("drawn");
        assert!(
            frame.top() >= px(0.0) && frame.bottom() <= px(600.0),
            "{frame:?}"
        );
        assert!(
            confirm.top() >= body.bottom() && confirm.bottom() <= frame.bottom(),
            "Confirm {confirm:?} stays under the body {body:?}, in the dialog {frame:?}"
        );
        let scroll = dialog.read_with(cx, |d, _| d.scroll.clone());
        assert!(
            scroll.handle().max_offset().y > px(0.0),
            "the body, not the dialog, scrolls"
        );
        // A touchpad swipe over the body moves the body, and only it.
        let before = scroll.handle().offset().y;
        cx.simulate_event(gpui::ScrollEvent {
            position: body.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-120.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            scroll.handle().offset().y < before,
            "the swipe scrolled the body"
        );
        assert_eq!(
            cx.debug_bounds("dialog-confirm"),
            Some(confirm),
            "Confirm stays put while the body scrolls"
        );
    }

    #[gpui::test]
    fn a_bad_name_is_refused_before_asking_the_tracker(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let (dialog, cx) = cx.add_window_view(|window, cx| {
            ListDialog::new(
                services.clone(),
                OpenListDialog::Create(MediaKind::Anime),
                window,
                cx,
            )
        });
        cx.simulate_input(" leading space");
        cx.simulate_keystrokes("enter");
        dialog.read_with(cx, |d, _| {
            assert!(d.hint.is_some());
            assert!(matches!(d.step, Step::Edit));
        });
    }

    #[gpui::test]
    fn the_wheel_scrolls_a_long_dialog_smoothly(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let request = OpenListDialog::AddTo {
            kind: MediaKind::Manga,
            media: RemoteId(10),
            current: Vec::new(),
            available: (1..=30).map(|n| format!("Shelf {n}")).collect(),
        };
        let (dialog, cx) =
            cx.add_window_view(|window, cx| ListDialog::new(services.clone(), request, window, cx));
        let scroll = dialog.read_with(cx, |d, _| d.scroll.clone());
        crate::scroll::testing::assert_wheel_is_eased(
            cx,
            &scroll,
            gpui::point(px(230.0), px(300.0)),
        );
    }

    #[gpui::test]
    fn blank_and_repeated_list_names_are_told_apart(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let names: Vec<String> = [
            "Shelf",
            "\u{202e}Shelf",
            "\u{3164}",
            "\u{2800}\u{200b}",
            "Sh\u{200b}elf",
            "Other",
        ]
        .map(str::to_owned)
        .into();
        let labels = cx.update(|cx| list_labels(&names, cx));
        assert_eq!(
            labels,
            [
                "Shelf",
                "Shelf (2)",
                "Untitled list",
                "Untitled list (2)",
                "Shelf (3)",
                "Other"
            ]
        );
        // A number never gives a label another list already has.
        let taken: Vec<String> = ["Shelf", "Sh\u{200b}elf", "Shelf (2)", "Shelf"]
            .map(str::to_owned)
            .into();
        let labels = cx.update(|cx| list_labels(&taken, cx));
        assert_eq!(labels, ["Shelf", "Shelf (2)", "Shelf (2) (2)", "Shelf (3)"]);
        let one = cx.update(|cx| list_label_in(&names, "\u{3164}", cx));
        assert_eq!(one, "Untitled list");
        let missing = cx.update(|cx| list_label_in(&names, "\u{202e}New", cx));
        assert_eq!(missing, "New");
        // A reserved default-ignorable code point shows nothing either.
        let reserved = cx.update(|cx| list_labels(&["\u{e0200}".to_owned()], cx));
        assert_eq!(reserved, ["Untitled list"]);
        cx.update(|cx| cx.set_global(crate::i18n::I18n::new("es")));
        let es = cx.update(|cx| list_labels(&names[2..3], cx));
        assert_eq!(es, ["Lista sin título"]);
    }

    #[test]
    fn the_dry_run_shows_hidden_characters() {
        assert_eq!(
            escape_hidden("{\n  \"name\": \"\u{202e}Shelf\u{200b}\u{fe0f}\u{7}\"\n}"),
            "{\n  \"name\": \"\\u{202e}Shelf\\u{200b}\\u{fe0f}\\u{0007}\"\n}"
        );
        assert_eq!(escape_hidden("Weekend reads 語"), "Weekend reads 語");
    }
}
