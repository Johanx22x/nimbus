// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Feeds: the feeds the user added (ADR 0018), each with its
//! type, what it is searched for (manga, anime or both), its address, whether searches use it, and Test and Edit; the
//! editor ([`editor::FeedEditor`]) adds, changes and removes them.
//!
//! The screen ships no feed and suggests none (ADR 0004): with no feed
//! it is a title and "Add feed". Every call to the feeds runs off the UI
//! thread. Errors are said in the app's words: nothing a server sent is
//! shown as an error.

pub mod editor;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement as _, Styled, Task, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use sources::{SearchError, feed::FeedError as ParseError, search::TestReport};
use tracker::secret::{StoreStatus, Unavailable};

use super::{
    ButtonKind, action_button, button,
    icons::{Icon, icon},
    state_panel,
};
use crate::{
    feeds::{
        DeleteError, FeedError, FeedId, FeedKind, FeedMedia, FileState, KeyEdit, KeyError,
        TemplateError,
        service::{EditError, FeedsService, Snapshot, TestError},
    },
    i18n::Translate,
    theme::Theme,
};
use editor::{EditorEvent, FeedEditor};

/// A message to show: its id and, for some, an HTTP status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The message id.
    pub id: &'static str,
    /// The HTTP status, for the messages that take one.
    pub status: Option<u16>,
}

impl Problem {
    const fn of(id: &'static str) -> Self {
        Self { id, status: None }
    }

    /// The message, in the current language.
    #[must_use]
    pub fn text(self, cx: &gpui::App) -> SharedString {
        match self.status {
            Some(s) => {
                let mut args = FluentArgs::new();
                args.set("status", s);
                cx.t_args(self.id, &args)
            }
            None => cx.t(self.id),
        }
    }
}

/// What a template error says, under the address field.
#[must_use]
pub fn template_problem(e: &TemplateError) -> &'static str {
    match e {
        TemplateError::Empty => "feeds-url-error-empty",
        TemplateError::TooLong => "feeds-url-error-too-long",
        TemplateError::BadCharacter => "feeds-url-error-character",
        TemplateError::NotAbsolute | TemplateError::Scheme => "feeds-url-error-scheme",
        TemplateError::PlaceholderInHost => "feeds-url-error-placeholder-host",
        TemplateError::Credentials => "feeds-url-error-credentials",
        TemplateError::BadHost => "feeds-url-error-host",
        TemplateError::PlainHttpToPublicHost => "feeds-url-error-plain-http",
        TemplateError::UnknownPlaceholder(_) => "feeds-url-error-placeholder",
        TemplateError::UnbalancedBrace => "feeds-url-error-brace",
        TemplateError::KeyInTemplate => "feeds-url-error-key",
    }
}

/// What a feed check says; the field it belongs to is the caller's.
#[must_use]
pub fn feed_problem(e: &FeedError) -> &'static str {
    match e {
        FeedError::NoName => "feeds-name-error-empty",
        FeedError::Url(t) => template_problem(t),
        FeedError::CategoriesNeedTorznab => "feeds-url-error-category",
        FeedError::TooManyCategories => "feeds-error-categories",
        FeedError::TooManyFeeds => "feeds-error-too-many",
        FeedError::ReadOnly => "feeds-error-read-only",
        FeedError::NotFound => "feeds-error-not-found",
        FeedError::BadId | FeedError::DuplicateId | FeedError::NoMedia | FeedError::NoRandom => {
            "feeds-error-failed"
        }
    }
}

/// What a failed request says. Never the server's own text: an
/// indexer's error, a content type, a redirect target are all left out.
#[must_use]
pub fn search_problem(e: &SearchError) -> Problem {
    use sources::template::TemplateError as Expand;
    match e {
        SearchError::Template(Expand::MissingApiKey | Expand::InvalidApiKey) => {
            Problem::of("feeds-test-error-key")
        }
        SearchError::Template(_) | SearchError::BadUrl => Problem::of("feeds-test-error-address"),
        SearchError::PlainHttp => Problem::of("feeds-url-error-plain-http"),
        SearchError::LocalAddress => Problem::of("feeds-test-error-local"),
        SearchError::NotLocal => Problem::of("feeds-test-error-not-local"),
        SearchError::Redirect(_) => Problem::of("feeds-test-error-redirect"),
        SearchError::Unauthorized(s) => Problem {
            id: "feeds-test-error-refused",
            status: Some(*s),
        },
        SearchError::RateLimited => Problem::of("feeds-test-error-rate-limited"),
        SearchError::Status(s) => Problem {
            id: "feeds-test-error-status",
            status: Some(*s),
        },
        SearchError::TooLarge { .. } | SearchError::Feed(ParseError::TooLarge { .. }) => {
            Problem::of("feeds-test-error-too-large")
        }
        SearchError::Feed(ParseError::Indexer { .. }) => Problem::of("feeds-test-error-indexer"),
        SearchError::ContentType(_) | SearchError::Feed(_) | SearchError::NotATorrent => {
            Problem::of("feeds-test-error-not-a-feed")
        }
        SearchError::Timeout => Problem::of("feeds-test-error-timeout"),
        SearchError::Unreachable => Problem::of("feeds-test-error-unreachable"),
        SearchError::Tls => Problem::of("feeds-test-error-tls"),
        SearchError::Connection => Problem::of("feeds-test-error-connection"),
        SearchError::Failed => Problem::of("feeds-test-error-failed"),
        SearchError::Cancelled => Problem::of("feeds-test-error-cancelled"),
    }
}

/// What a keyring error says.
#[must_use]
pub fn key_problem(e: &KeyError) -> &'static str {
    match e {
        KeyError::Invalid => "feeds-key-error-invalid",
        KeyError::Corrupt => "feeds-key-error-corrupt",
        KeyError::Unavailable(_) => "feeds-key-error-unavailable",
    }
}

/// What a failed test says.
#[must_use]
pub fn test_problem(e: &TestError) -> Problem {
    match e {
        TestError::Feed(f) => Problem::of(feed_problem(f)),
        TestError::Key(k) => Problem::of(key_problem(k)),
        TestError::Search(s) => search_problem(s),
    }
}

/// What a failed save says.
#[must_use]
pub fn edit_problem(e: &EditError) -> Problem {
    match e {
        EditError::Feed(f) => Problem::of(feed_problem(f)),
        EditError::NeedsKey => Problem::of("feeds-key-error-needed"),
        EditError::Address(s) => search_problem(s),
        EditError::Save(crate::feeds::SaveError::ChangedOnDisk) => {
            Problem::of("feeds-error-changed")
        }
        EditError::Save(_) => Problem::of("feeds-error-save"),
    }
}

/// What a failed delete says.
#[must_use]
pub fn delete_problem(e: &DeleteError) -> Problem {
    match e {
        DeleteError::Feed(f) => Problem::of(feed_problem(f)),
        DeleteError::Key(_) => Problem::of("feeds-error-delete-key"),
        DeleteError::Save(_) => Problem::of("feeds-error-save"),
    }
}

/// The label of a kind.
#[must_use]
pub fn kind_label(kind: FeedKind) -> &'static str {
    match kind {
        FeedKind::Rss => "feeds-kind-rss",
        FeedKind::Atom => "feeds-kind-atom",
        FeedKind::Torznab => "feeds-kind-torznab",
    }
}

/// The label of a media.
#[must_use]
pub fn media_label(media: FeedMedia) -> &'static str {
    match media {
        FeedMedia::Manga => "media-manga",
        FeedMedia::Anime => "media-anime",
    }
}

/// A small label of data on a row: a kind, a count, a state.
pub fn tag(text: SharedString, color: gpui::Rgba, cx: &gpui::App) -> gpui::Div {
    let theme = Theme::get(cx);
    div()
        .flex_none()
        .px(px(7.0))
        .py(theme.spacing.xxs)
        .rounded(theme.radii.sm)
        .bg(theme.colors.surface_raised)
        .text_color(color)
        .text_size(theme.text.micro)
        .line_height(relative(theme.line.control))
        .font_weight(theme.weights.bold)
        .whitespace_nowrap()
        .child(text)
}

/// A row's test, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub enum RowTest {
    /// Waiting for the answer.
    Running,
    /// It answered.
    Done(Box<TestReport>),
    /// It failed.
    Failed(Problem),
}

/// The feeds list.
pub struct FeedsView {
    service: FeedsService,
    snapshot: Option<Snapshot>,
    editor: Option<Entity<FeedEditor>>,
    /// The control that opened the editor: focus goes back to it.
    opener: Option<FocusHandle>,
    /// The list's own focus, for when the opener is gone.
    focus: FocusHandle,
    tests: HashMap<FeedId, RowTest>,
    /// Where keys go, once the keyring was opened: a save that fell back
    /// to memory is said above the list.
    keys: Option<StoreStatus>,
    /// Running tests: dropping one forgets its answer.
    running: HashMap<FeedId, Task<()>>,
    load: Option<Task<()>>,
    /// Frames drawn, for tests.
    #[cfg(test)]
    pub(crate) frames: usize,
}

impl FeedsView {
    /// The list of `service`'s feeds, loaded off the UI thread.
    pub fn new(service: FeedsService, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            service,
            snapshot: None,
            editor: None,
            opener: None,
            focus: cx.focus_handle(),
            tests: HashMap::new(),
            keys: None,
            running: HashMap::new(),
            load: None,
            #[cfg(test)]
            frames: 0,
        };
        view.reload(cx);
        view
    }

    /// Reads the feeds again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let read =
            cx.background_spawn(async move { (service.snapshot(), service.key_status_if_open()) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let (snapshot, keys) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.keys = keys;
                this.tests
                    .retain(|id, _| snapshot.feeds.iter().any(|f| f.id() == id));
                this.snapshot = Some(snapshot);
                this.load = None;
                cx.notify();
            });
        }));
    }

    /// The feeds as last read; `None` until they are.
    #[must_use]
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// The open editor.
    #[must_use]
    pub fn editor(&self) -> Option<&Entity<FeedEditor>> {
        self.editor.as_ref()
    }

    /// A row's last test.
    #[must_use]
    pub fn row_test(&self, id: &FeedId) -> Option<&RowTest> {
        self.tests.get(id)
    }

    /// Opens the editor on the feed `id`, or on a new feed.
    pub fn open_editor(&mut self, id: Option<FeedId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() {
            return;
        }
        let feed = id.and_then(|id| {
            self.snapshot
                .as_ref()
                .and_then(|s| s.feeds.iter().find(|f| *f.id() == id).cloned())
        });
        let adding = feed.is_none();
        self.opener = window.focused(cx);
        let service = self.service.clone();
        let editor = cx.new(|cx| FeedEditor::new(service, feed, window, cx));
        cx.subscribe_in(
            &editor,
            window,
            move |this, _, event: &EditorEvent, window, cx| {
                this.editor = None;
                if let EditorEvent::Saved(id) | EditorEvent::Removed(id) = event {
                    this.tests.remove(id);
                    this.running.remove(id);
                    this.reload(cx);
                }
                // Back to the control that opened the editor, unless the
                // list changed under it: a feed added (the empty state's
                // button is gone) or removed (its row is).
                let opener = this.opener.take();
                let moved = match event {
                    EditorEvent::Close => false,
                    EditorEvent::Saved(_) => adding,
                    EditorEvent::Removed(_) => true,
                };
                let back = opener
                    .filter(|_| !moved)
                    .unwrap_or_else(|| this.focus.clone());
                window.focus(&back, cx);
                cx.notify();
            },
        )
        .detach();
        self.editor = Some(editor);
        cx.notify();
    }

    /// Closes the editor without a change, as Cancel does: for a screen
    /// that is left with it open.
    pub fn close_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, FeedEditor::close);
        }
    }

    /// Runs the saved feed `id`'s test with an empty query.
    pub fn test(&mut self, id: &FeedId, cx: &mut Context<Self>) {
        let Some(feed) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.feeds.iter().find(|f| f.id() == id).cloned())
        else {
            return;
        };
        self.tests.insert(id.clone(), RowTest::Running);
        let service = self.service.clone();
        let key = id.clone();
        let answer = cx.background_spawn(async move {
            service.test(Some(feed.id()), feed.draft(), KeyEdit::Keep, "")
        });
        let task = cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let shown = match answer {
                    Ok(report) => RowTest::Done(Box::new(report)),
                    Err(e) => RowTest::Failed(test_problem(&e)),
                };
                this.tests.insert(key.clone(), shown);
                this.running.remove(&key);
                cx.notify();
            });
        });
        self.running.insert(id.clone(), task);
        cx.notify();
    }

    /// Keys kept in memory are lost on quit: said once above the list,
    /// after a save fell back to memory.
    fn memory_line(&self, cx: &gpui::App) -> Option<gpui::Div> {
        let text = match &self.keys {
            Some(StoreStatus::MemoryOnly(Unavailable::NoService)) => cx.t("feeds-key-memory-only"),
            Some(StoreStatus::MemoryOnly(_)) => cx.t("feeds-key-memory-locked"),
            _ => return None,
        };
        let theme = Theme::get(cx);
        let c = theme.colors;
        Some(
            div()
                .debug_selector(|| "feeds-keys-in-memory".into())
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .text_size(theme.text.caption)
                .text_color(c.accent)
                .child(icon(Icon::Alert, 16.0, c.accent))
                .child(text),
        )
    }

    /// The file's problem, said once above the list.
    fn file_problem(state: &FileState, cx: &gpui::App) -> Option<SharedString> {
        match state {
            FileState::Missing | FileState::Ok => None,
            FileState::Unreadable(_) => Some(cx.t("feeds-file-unreadable")),
            FileState::TooNew(_) => Some(cx.t("feeds-file-too-new")),
            FileState::Invalid(bad) => {
                let mut args = FluentArgs::new();
                args.set("count", bad.len());
                Some(cx.t_args("feeds-file-invalid", &args))
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "the row's text, tags and buttons")]
    fn row(
        &self,
        i: usize,
        feed: &crate::feeds::Feed,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let id = feed.id().clone();
        let (test_id, edit_id) = (id.clone(), id.clone());
        let me = cx.entity().downgrade();
        let me_edit = me.clone();
        let mut tags = vec![tag(cx.t(kind_label(feed.kind())), c.text_sub, cx).into_any_element()];
        // What the feed is searched for, next to its type.
        tags.extend(feed.media().iter().map(|&m| {
            let name = m.as_str();
            div()
                .debug_selector(move || format!("feed-media-{i}-{name}"))
                .child(super::kind_badge(
                    match m {
                        FeedMedia::Manga => crate::nav::MediaKind::Manga,
                        FeedMedia::Anime => crate::nav::MediaKind::Anime,
                    },
                    cx,
                ))
                .into_any_element()
        }));
        if feed.plain_http() {
            tags.push(tag(cx.t("feeds-tag-local-http"), c.accent, cx).into_any_element());
        }
        if !feed.enabled() {
            tags.push(tag(cx.t("feeds-tag-off"), c.text_muted, cx).into_any_element());
        }
        let outcome = self.tests.get(&id).map(|t| Self::outcome(i, t, cx));
        div()
            .debug_selector(move || format!("feed-row-{i}"))
            .px(px(18.0))
            .py(theme.spacing.md)
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x(theme.spacing.lg)
                    .gap_y(theme.spacing.sm)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(theme.spacing.sm)
                                    .child(
                                        div()
                                            .debug_selector(move || format!("feed-name-{i}"))
                                            .min_w_0()
                                            .text_size(theme.text.body)
                                            .font_weight(theme.weights.semibold)
                                            .text_color(c.text)
                                            .child(SharedString::from(feed.name().to_owned())),
                                    )
                                    .children(tags),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(theme.text.small)
                                    .text_color(c.text_muted)
                                    .child(SharedString::from(feed.url().as_str().to_owned())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(theme.spacing.sm)
                            .child(
                                div()
                                    .debug_selector(move || format!("feed-test-{i}"))
                                    .child(button(
                                        ("feed-test", i),
                                        cx.t("feeds-test"),
                                        false,
                                        cx,
                                        {
                                            move |_, _, cx| {
                                                let _ = me
                                                    .update(cx, |this, cx| this.test(&test_id, cx));
                                            }
                                        },
                                    )),
                            )
                            .when(writable, |d| {
                                d.child(
                                    div()
                                        .debug_selector(move || format!("feed-edit-{i}"))
                                        .child(button(
                                            ("feed-edit", i),
                                            cx.t("feeds-edit"),
                                            false,
                                            cx,
                                            {
                                                move |_, window, cx| {
                                                    let id = edit_id.clone();
                                                    let _ = me_edit.update(cx, |this, cx| {
                                                        this.open_editor(Some(id), window, cx);
                                                    });
                                                }
                                            },
                                        )),
                                )
                            }),
                    ),
            )
            .children(outcome)
            .into_any_element()
    }

    /// A row's test outcome: the counts, or the error.
    fn outcome(i: usize, test: &RowTest, cx: &gpui::App) -> gpui::AnyElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let line = div()
            .debug_selector(move || format!("feed-outcome-{i}"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .text_size(theme.text.small);
        match test {
            RowTest::Running => line
                .text_color(c.text_muted)
                .child(cx.t("feeds-testing"))
                .into_any_element(),
            RowTest::Failed(p) => line
                .text_color(c.error)
                .child(icon(Icon::Alert, 14.0, c.error))
                .child(p.text(cx))
                .into_any_element(),
            RowTest::Done(r) => line.children(editor::report_tags(r, cx)).into_any_element(),
        }
    }
}

impl Render for FeedsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.frames += 1;
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let Some(snapshot) = self.snapshot.clone() else {
            return div()
                .id("feeds-loading")
                .debug_selector(|| "feeds-loading".into());
        };
        let writable = snapshot.state.writable();
        let problem = Self::file_problem(&snapshot.state, cx);
        let memory = self.memory_line(cx);
        let add = cx.entity().downgrade();
        let add_button = action_button("feeds-add", cx.t("feeds-add"), ButtonKind::Primary, cx)
            .debug_selector(|| "feeds-add".into())
            .on_click(move |_, window, cx| {
                let _ = add.update(cx, |this, cx| this.open_editor(None, window, cx));
            });
        let body = if snapshot.feeds.is_empty() {
            state_panel(
                "feeds-empty",
                Some(Icon::Feeds),
                cx.t("feeds-empty"),
                None,
                cx,
            )
            .when(writable, |d| {
                d.child(div().pt(theme.spacing.sm).child(add_button))
            })
            .into_any_element()
        } else {
            let last = snapshot.feeds.len() - 1;
            let rows: Vec<_> = snapshot
                .feeds
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let row = self.row(i, f, writable, cx);
                    div()
                        .when(i < last, |d| d.border_b_1().border_color(c.border))
                        .child(row)
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(
                    div()
                        .debug_selector(|| "feeds-list".into())
                        .flex()
                        .flex_col()
                        .rounded(theme.radii.xl)
                        .bg(c.surface)
                        .children(rows),
                )
                .when(writable, |d| d.child(div().flex().child(add_button)))
                .into_any_element()
        };
        div()
            .id("feeds")
            .track_focus(&self.focus)
            .debug_selector(|| "feeds".into())
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .children(memory)
            .when_some(problem, |d, text| {
                d.child(
                    div()
                        .debug_selector(|| "feeds-file-problem".into())
                        .flex()
                        .items_center()
                        .gap(theme.spacing.sm)
                        .text_size(theme.text.caption)
                        .text_color(c.error)
                        .child(icon(Icon::Alert, 16.0, c.error))
                        .child(text),
                )
            })
            .child(body)
    }
}
