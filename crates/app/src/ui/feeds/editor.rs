// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The feed editor: a dialog to add a feed or change one, test it before
//! saving, and remove it.
//!
//! The API key goes to the keyring only, and is never shown back: a feed
//! with a stored key says "Key saved", with Replace and Remove. The
//! address is checked as it is typed, by the same checks as the file's.
//! A test runs one query off the UI thread and shows what came back as
//! data: the counts, the first titles, and for Torznab the indexer's
//! categories, which are then the ones to pick from.

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Task, Window, div, prelude::FluentBuilder as _, px,
};
use sources::{
    Network,
    feed::{Caps, FeedKind as Format},
    search::TestReport,
};
use tracker::secret::{StoreStatus, Unavailable};

use super::{
    Problem, delete_problem, edit_problem, feed_problem, kind_label, media_label, tag,
    template_problem, test_problem,
};
use crate::{
    feeds::{
        Feed, FeedDraft, FeedError, FeedId, FeedKind, FeedMedia, KeyEdit, Placeholder, Transport,
        UrlTemplate,
        config::MAX_NAME,
        keys::MAX_KEY_LEN,
        parse_key,
        service::{EditError, FeedsService},
        template::MAX_LEN,
    },
    i18n::Translate,
    scroll::{SmoothScrollHandle, smooth_scroll},
    theme::Theme,
    ui::{
        ButtonKind, action_button, button, chip_with,
        entry::controls::{check_box, field_label, switch_row},
        ghost_button,
        icons::{Icon, icon},
        input::{FieldEvent, TextField},
        primary_button, scrollbar, segmented,
    },
};

/// The widest the dialog gets.
pub const DIALOG_MAX: gpui::Pixels = px(640.0);

/// Longest test query, in characters.
const MAX_QUERY: usize = 200;

/// The kinds, in the order the switch shows them.
const KINDS: [FeedKind; 3] = [FeedKind::Rss, FeedKind::Atom, FeedKind::Torznab];

/// The placeholders offered under the address, with the kinds they suit.
const TOKENS: [(Placeholder, &str); 3] = [
    (Placeholder::Query, "{query}"),
    (Placeholder::ApiKey, "{apikey}"),
    (Placeholder::Category, "{category}"),
];

/// Torznab search modes shown when an indexer offers them.
const MODES: [(&str, &str); 5] = [
    ("search", "feeds-mode-search"),
    ("book-search", "feeds-mode-book"),
    ("tv-search", "feeds-mode-tv"),
    ("movie-search", "feeds-mode-movie"),
    ("music-search", "feeds-mode-music"),
];

/// What the editor reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// Closed without a change.
    Close,
    /// The feed was saved.
    Saved(FeedId),
    /// The feed and its key were removed.
    Removed(FeedId),
}

/// The key of the feed being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyState {
    /// Still asking the keyring.
    Loading,
    /// No key stored: the field is shown.
    Empty,
    /// A key is stored; it is not shown.
    Saved,
    /// A key is stored and the field is open to replace it.
    Replacing,
    /// The stored key goes on save, unless one is typed.
    Removing,
}

/// The editor's test.
#[derive(Clone, Debug, PartialEq)]
pub enum TestState {
    /// Not run.
    Idle,
    /// Waiting for the answer.
    Running,
    /// It answered.
    Done(Box<TestReport>),
    /// It failed.
    Failed(Problem),
}

/// Which field changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Url,
    Key,
    Query,
}

/// The dialog.
pub struct FeedEditor {
    service: FeedsService,
    feed: Option<Feed>,
    name: Entity<TextField>,
    url: Entity<TextField>,
    key_field: Entity<TextField>,
    query: Entity<TextField>,
    kind: FeedKind,
    enabled: bool,
    categories: Vec<u32>,
    media: Vec<FeedMedia>,
    key: KeyState,
    /// Where the keyring keeps keys, once known.
    store: Option<StoreStatus>,
    name_error: Option<&'static str>,
    url_error: Option<&'static str>,
    key_error: Option<&'static str>,
    error: Option<Problem>,
    test: TestState,
    /// The indexer's categories from the last test, flattened: id, name,
    /// and whether it is a subcategory.
    offered: Vec<(u32, SharedString, bool)>,
    confirm_remove: bool,
    busy: bool,
    task: Option<Task<()>>,
    test_task: Option<Task<()>>,
    key_task: Option<Task<()>>,
    scroll: SmoothScrollHandle,
    trap: FocusHandle,
}

impl EventEmitter<EditorEvent> for FeedEditor {}

/// An id for a draft not saved yet.
fn draft_id() -> FeedId {
    FeedId::parse("draft").unwrap_or_else(|_| unreachable!("a valid id"))
}

/// What is wrong with the address `url` for a feed of `kind`, if
/// anything: the file's checks, then the fetcher's.
#[must_use]
pub fn url_problem(url: &str, kind: FeedKind) -> Option<&'static str> {
    let template = match UrlTemplate::parse(url) {
        Ok(t) => t,
        Err(e) => return Some(template_problem(&e)),
    };
    if kind != FeedKind::Torznab && template.uses(Placeholder::Category) {
        return Some("feeds-url-error-category");
    }
    match sources::template::UrlTemplate::parse(url) {
        Err(_) => Some("feeds-url-error-unsupported"),
        Ok(t) => Network::of(&t).err().map(|_| "feeds-url-error-host"),
    }
}

impl FeedEditor {
    /// An editor for `feed`, or for a new feed.
    pub fn new(
        service: FeedsService,
        feed: Option<Feed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |placeholder: &str, max: usize, cx: &mut Context<Self>| {
            let placeholder = cx.t(placeholder);
            cx.new(|cx| TextField::new(placeholder, max, cx))
        };
        let name = field("feeds-name-placeholder", MAX_NAME, cx);
        let url = field("feeds-url-placeholder", MAX_LEN, cx);
        let key_placeholder = cx.t("feeds-key-placeholder");
        let key_field = cx.new(|cx| TextField::new(key_placeholder, MAX_KEY_LEN, cx).masked());
        let query = field("feeds-query-placeholder", MAX_QUERY, cx);
        if let Some(f) = &feed {
            name.update(cx, |t, cx| t.insert(f.name(), cx));
            url.update(cx, |t, cx| t.insert(f.url().as_str(), cx));
        }
        let fields = [
            (&name, Field::Name),
            (&url, Field::Url),
            (&key_field, Field::Key),
            (&query, Field::Query),
        ];
        for (f, which) in fields {
            cx.subscribe(f, move |this, _, event, cx| match event {
                FieldEvent::Cancel => this.close(cx),
                FieldEvent::Submit if which == Field::Query => this.run_test(cx),
                FieldEvent::Submit => this.save(cx),
                FieldEvent::Changed => this.changed(which, cx),
            })
            .detach();
        }
        let handle = gpui::Focusable::focus_handle(name.read(cx), cx);
        window.focus(&handle, cx);
        let trap = cx.focus_handle();
        crate::ui::hold_focus(&trap, cx);
        let draft = feed.as_ref().map(Feed::draft);
        let mut editor = Self {
            service,
            name,
            url,
            key_field,
            query,
            kind: draft.as_ref().map_or(FeedKind::Rss, |d| d.kind),
            enabled: draft.as_ref().is_none_or(|d| d.enabled),
            categories: draft
                .as_ref()
                .map_or_else(Vec::new, |d| d.categories.clone()),
            media: draft.map_or_else(|| vec![FeedMedia::Manga], |d| d.media),
            key: if feed.is_some() {
                KeyState::Loading
            } else {
                KeyState::Empty
            },
            feed,
            store: None,
            name_error: None,
            url_error: None,
            key_error: None,
            error: None,
            test: TestState::Idle,
            offered: Vec::new(),
            confirm_remove: false,
            busy: false,
            task: None,
            test_task: None,
            key_task: None,
            scroll: SmoothScrollHandle::new(),
            trap,
        };
        editor.ask_keyring(cx);
        editor
    }

    /// Asks the keyring, off the UI thread, whether the feed has a key and
    /// where keys go.
    fn ask_keyring(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let id = self.feed.as_ref().map(|f| f.id().clone());
        let answer = cx.background_spawn(async move {
            let has = id.map(|id| service.has_key(&id));
            (has, service.key_status())
        });
        self.key_task = Some(cx.spawn(async move |this, cx| {
            let (has, status) = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.store = Some(status);
                if this.key == KeyState::Loading {
                    this.key = match has {
                        Some(Ok(true)) => KeyState::Saved,
                        Some(Err(e)) => {
                            this.key_error = Some(super::key_problem(&e));
                            KeyState::Empty
                        }
                        _ => KeyState::Empty,
                    };
                }
                cx.notify();
            });
        }));
    }

    /// Closes without a change. While a save or removal runs it waits
    /// for the answer: a success closes the editor and the list shows it,
    /// a failure is shown here rather than lost.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            cx.emit(EditorEvent::Close);
        }
    }

    /// The feed being edited, `None` for a new one.
    #[must_use]
    pub fn feed(&self) -> Option<&Feed> {
        self.feed.as_ref()
    }

    /// The name field.
    #[must_use]
    pub fn name_field(&self) -> &Entity<TextField> {
        &self.name
    }

    /// The address field.
    #[must_use]
    pub fn url_field(&self) -> &Entity<TextField> {
        &self.url
    }

    /// The key field.
    #[must_use]
    pub fn key_field(&self) -> &Entity<TextField> {
        &self.key_field
    }

    /// The test query field.
    #[must_use]
    pub fn query_field(&self) -> &Entity<TextField> {
        &self.query
    }

    /// The key's state.
    #[must_use]
    pub fn key_state(&self) -> KeyState {
        self.key
    }

    /// The test's state.
    #[must_use]
    pub fn test_state(&self) -> &TestState {
        &self.test
    }

    /// The error under the address, if any.
    #[must_use]
    pub fn url_error(&self) -> Option<&'static str> {
        self.url_error
    }

    /// The error under the name, if any.
    #[must_use]
    pub fn name_error(&self) -> Option<&'static str> {
        self.name_error
    }

    /// The error under the key, if any.
    #[must_use]
    pub fn key_error(&self) -> Option<&'static str> {
        self.key_error
    }

    /// The error by the buttons, if any.
    #[must_use]
    pub fn error(&self) -> Option<Problem> {
        self.error
    }

    /// The categories picked.
    #[must_use]
    pub fn categories(&self) -> &[u32] {
        &self.categories
    }

    /// The kind picked.
    #[must_use]
    pub fn kind(&self) -> FeedKind {
        self.kind
    }

    fn changed(&mut self, which: Field, cx: &mut Context<Self>) {
        match which {
            Field::Name => self.name_error = None,
            Field::Url => self.check_url(cx),
            Field::Key => self.key_error = None,
            Field::Query => {}
        }
        self.error = None;
        self.confirm_remove = false;
        cx.notify();
    }

    fn check_url(&mut self, cx: &Context<Self>) {
        let url = self.url.read(cx).text().trim().to_owned();
        self.url_error = if url.is_empty() {
            None
        } else {
            url_problem(&url, self.kind)
        };
    }

    /// Picks the feed's kind.
    pub fn set_kind(&mut self, kind: FeedKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.check_url(cx);
        cx.notify();
    }

    /// Turns `media` on or off for the feed. The last one on stays on: a
    /// feed is searched for something, and "Use in searches" is the
    /// switch that turns it off.
    pub fn toggle_media(&mut self, media: FeedMedia, cx: &mut Context<Self>) {
        if let Some(at) = self.media.iter().position(|m| *m == media) {
            if self.media.len() > 1 {
                self.media.remove(at);
            }
        } else {
            self.media.push(media);
        }
        self.error = None;
        cx.notify();
    }

    /// What the feed is searched for.
    #[must_use]
    pub fn media(&self) -> &[FeedMedia] {
        &self.media
    }

    /// Turns the feed on or off for searches.
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.enabled = enabled;
        cx.notify();
    }

    /// Picks or unpicks the Torznab category `id`.
    pub fn toggle_category(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(at) = self.categories.iter().position(|c| *c == id) {
            self.categories.remove(at);
        } else {
            self.categories.push(id);
        }
        self.error = None;
        cx.notify();
    }

    /// Opens the key field to replace the stored key.
    pub fn replace_key(&mut self, cx: &mut Context<Self>) {
        if self.key == KeyState::Saved {
            self.key = KeyState::Replacing;
            cx.notify();
        }
    }

    /// Marks the stored key to be removed on save.
    pub fn remove_key(&mut self, cx: &mut Context<Self>) {
        if matches!(self.key, KeyState::Saved | KeyState::Replacing) {
            self.key = KeyState::Removing;
            self.key_field.update(cx, TextField::clear);
            cx.notify();
        }
    }

    /// Keeps the stored key after all.
    pub fn keep_key(&mut self, cx: &mut Context<Self>) {
        if matches!(self.key, KeyState::Replacing | KeyState::Removing) {
            self.key = KeyState::Saved;
            self.key_field.update(cx, TextField::clear);
            self.key_error = None;
            cx.notify();
        }
    }

    /// The fields as a draft.
    fn draft(&self, cx: &gpui::App) -> FeedDraft {
        FeedDraft {
            name: self.name.read(cx).text().to_owned(),
            kind: self.kind,
            url: self.url.read(cx).text().trim().to_owned(),
            categories: if self.kind == FeedKind::Torznab {
                self.categories.clone()
            } else {
                Vec::new()
            },
            enabled: self.enabled,
            media: self.media.clone(),
        }
    }

    /// What to do with the key: the one typed, if any, else keep or
    /// remove the stored one.
    fn key_edit(&self, cx: &gpui::App) -> Result<KeyEdit, &'static str> {
        let typed = self.key_field.read(cx).text().trim();
        let open = matches!(
            self.key,
            KeyState::Empty | KeyState::Replacing | KeyState::Removing
        );
        if open && !typed.is_empty() {
            return parse_key(typed)
                .map(KeyEdit::Set)
                .map_err(|_| "feeds-key-error-invalid");
        }
        Ok(if self.key == KeyState::Removing {
            KeyEdit::Remove
        } else {
            KeyEdit::Keep
        })
    }

    /// Puts a feed error under its field.
    fn show_feed_error(&mut self, e: &FeedError) {
        match e {
            FeedError::NoName => self.name_error = Some(feed_problem(e)),
            FeedError::Url(_) | FeedError::CategoriesNeedTorznab => {
                self.url_error = Some(feed_problem(e));
            }
            _ => self.error = Some(Problem::of(feed_problem(e))),
        }
    }

    /// Checks the fields; on a problem, shows it under its field.
    fn checked(&mut self, cx: &mut Context<Self>) -> Option<(FeedDraft, KeyEdit)> {
        let draft = self.draft(cx);
        let key = self.key_edit(cx);
        self.name_error = None;
        self.error = None;
        self.check_url(cx);
        let mut ok = self.url_error.is_none();
        if let Err(e) = Feed::new(draft_id(), draft.clone()) {
            self.show_feed_error(&e);
            ok = false;
        }
        let key = match key {
            Ok(k) => Some(k),
            Err(id) => {
                self.key_error = Some(id);
                None
            }
        };
        cx.notify();
        key.filter(|_| ok).map(|k| (draft, k))
    }

    /// Saves the feed, then its key, off the UI thread.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some((draft, key)) = self.checked(cx) else {
            return;
        };
        self.busy = true;
        let service = self.service.clone();
        let id = self.feed.as_ref().map(|f| f.id().clone());
        let answer = cx.background_spawn(async move { service.save(id.as_ref(), &draft, key) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match answer {
                    Ok(saved) => {
                        if let Some(e) = &saved.key_error {
                            tracing::warn!("feed {}: its old key was not removed: {e}", saved.id);
                        }
                        this.key_field.update(cx, TextField::clear);
                        cx.emit(EditorEvent::Saved(saved.id));
                    }
                    Err(EditError::Feed(e)) => this.show_feed_error(&e),
                    Err(EditError::NeedsKey) => this.key_error = Some("feeds-key-error-needed"),
                    Err(e) => this.error = Some(edit_problem(&e)),
                }
                cx.notify();
            });
        }));
    }

    /// Asks first; a second call removes the feed and its key.
    pub fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.feed.as_ref().map(|f| f.id().clone()) else {
            return;
        };
        if self.busy {
            return;
        }
        if !self.confirm_remove {
            self.confirm_remove = true;
            cx.notify();
            return;
        }
        self.confirm_remove = false;
        self.busy = true;
        let service = self.service.clone();
        let answer = cx.background_spawn({
            let id = id.clone();
            async move { service.delete(&id) }
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match answer {
                    Ok(()) => cx.emit(EditorEvent::Removed(id)),
                    Err(e) => this.error = Some(delete_problem(&e)),
                }
                cx.notify();
            });
        }));
    }

    /// Whether the remove button asks for its second press.
    #[must_use]
    pub fn confirming_remove(&self) -> bool {
        self.confirm_remove
    }

    /// Runs the test query on the fields as they are, off the UI thread.
    pub fn run_test(&mut self, cx: &mut Context<Self>) {
        let Some((draft, key)) = self.checked(cx) else {
            return;
        };
        self.test = TestState::Running;
        let service = self.service.clone();
        let id = self.feed.as_ref().map(|f| f.id().clone());
        let query = self.query.read(cx).text().to_owned();
        let answer =
            cx.background_spawn(async move { service.test(id.as_ref(), draft, key, &query) });
        // Replacing the task forgets the answer of an earlier test.
        self.test_task = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.test = match answer {
                    Ok(report) => {
                        if let Some(Ok(caps)) = &report.caps {
                            this.offered = offered(caps);
                        }
                        TestState::Done(Box::new(report))
                    }
                    Err(e) => TestState::Failed(test_problem(&e)),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn insert_token(&mut self, token: &str, cx: &mut Context<Self>) {
        self.url.update(cx, |f, cx| f.insert(token, cx));
    }
}

/// The kind a test's answer `r` reads as, when it is not `chosen`.
///
/// Torznab is told apart from RSS by its item attributes, so an answer
/// with no item reads as RSS whatever the feed is: for a feed picked as
/// Torznab that is not taken as a disagreement, and neither is an
/// answer whose capabilities request worked.
#[must_use]
pub fn read_as(chosen: FeedKind, r: &TestReport) -> Option<FeedKind> {
    let read = match r.kind {
        Format::Rss => FeedKind::Rss,
        Format::Atom => FeedKind::Atom,
        Format::Torznab => FeedKind::Torznab,
    };
    if read == chosen {
        return None;
    }
    let items = r.kept + r.dropped.total() + r.skipped;
    let unsure = chosen == FeedKind::Torznab
        && read == FeedKind::Rss
        && (items == 0 || matches!(r.caps, Some(Ok(_))));
    (!unsure).then_some(read)
}

/// The categories of `caps`, flattened in the indexer's order.
fn offered(caps: &Caps) -> Vec<(u32, SharedString, bool)> {
    let mut out = Vec::new();
    for c in &caps.categories {
        out.push((c.id, SharedString::from(c.name.clone()), false));
        for s in &c.subcategories {
            out.push((s.id, SharedString::from(s.name.clone()), true));
        }
    }
    out
}

/// A count as a tag, `id` taking `count`.
fn count_tag(id: &str, count: usize, color: gpui::Rgba, cx: &gpui::App) -> gpui::AnyElement {
    let mut args = FluentArgs::new();
    args.set("count", count);
    tag(cx.t_args(id, &args), color, cx).into_any_element()
}

/// What a test found, as tags: the format, the counts, the limits hit,
/// and what a Torznab indexer offers.
#[must_use]
pub fn report_tags(r: &TestReport, cx: &gpui::App) -> Vec<gpui::AnyElement> {
    let c = Theme::get(cx).colors;
    let kind = match r.kind {
        Format::Rss => FeedKind::Rss,
        Format::Atom => FeedKind::Atom,
        Format::Torznab => FeedKind::Torznab,
    };
    let mut tags = vec![
        tag(cx.t(kind_label(kind)), c.text_sub, cx).into_any_element(),
        count_tag("feeds-kept", r.kept, c.success, cx),
    ];
    let dropped = r.dropped.total();
    if dropped > 0 {
        tags.push(count_tag("feeds-dropped", dropped, c.text_sub, cx));
    }
    if r.skipped > 0 {
        tags.push(count_tag("feeds-skipped", r.skipped, c.text_sub, cx));
    }
    if r.truncated {
        tags.push(tag(cx.t("feeds-truncated"), c.accent, cx).into_any_element());
    }
    if r.incomplete {
        tags.push(tag(cx.t("feeds-incomplete"), c.accent, cx).into_any_element());
    }
    if let Some(Ok(caps)) = &r.caps {
        let all = caps
            .categories
            .iter()
            .map(|c| 1 + c.subcategories.len())
            .sum::<usize>();
        tags.push(count_tag("feeds-categories-count", all, c.text_sub, cx));
        for (mode, id) in MODES {
            if caps.searches.iter().any(|s| s.available && s.mode == mode) {
                tags.push(tag(cx.t(id), c.text_sub, cx).into_any_element());
            }
        }
    }
    tags
}

/// A labelled field: the label, the control, then its error or warning.
fn field(
    label: SharedString,
    control: impl IntoElement,
    error: Option<SharedString>,
    warning: Option<SharedString>,
    selector: &'static str,
    cx: &gpui::App,
) -> gpui::Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let line = |text: SharedString, color: gpui::Rgba, which: &'static str| {
        div()
            .debug_selector(move || format!("{selector}-{which}"))
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(theme.text.small)
            .text_color(color)
            .child(icon(Icon::Alert, 14.0, color))
            .child(text)
    };
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(field_label(label, cx))
        .child(control)
        .when_some(error, |d, e| d.child(line(e, c.error, "error")))
        .when_some(warning, |d, w| d.child(line(w, c.accent, "warning")))
}

impl FeedEditor {
    fn key_block(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let me = cx.entity().downgrade();
        let control = match self.key {
            KeyState::Loading => div().into_any_element(),
            KeyState::Saved => {
                let (replace, remove) = (me.clone(), me);
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(
                        div()
                            .debug_selector(|| "feed-key-saved".into())
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(theme.text.body)
                            .text_color(c.success)
                            .child(icon(Icon::Lock, 16.0, c.success))
                            .child(cx.t("feeds-key-saved")),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .debug_selector(|| "feed-key-replace".into())
                            .child(button(
                                "feed-key-replace",
                                cx.t("feeds-key-replace"),
                                false,
                                cx,
                                move |_, _, cx| {
                                    let _ = replace.update(cx, Self::replace_key);
                                },
                            )),
                    )
                    .child(
                        div()
                            .debug_selector(|| "feed-key-remove".into())
                            .child(button(
                                "feed-key-remove",
                                cx.t("feeds-key-remove"),
                                false,
                                cx,
                                move |_, _, cx| {
                                    let _ = remove.update(cx, Self::remove_key);
                                },
                            )),
                    )
                    .into_any_element()
            }
            KeyState::Empty | KeyState::Replacing | KeyState::Removing => {
                let back = matches!(self.key, KeyState::Replacing | KeyState::Removing);
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(div().flex_1().min_w_0().child(self.key_field.clone()))
                    .when(back, |d| {
                        d.child(
                            div().debug_selector(|| "feed-key-keep".into()).child(
                                action_button(
                                    "feed-key-keep",
                                    cx.t("feeds-key-keep"),
                                    ButtonKind::Ghost,
                                    cx,
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = me.update(cx, Self::keep_key);
                                }),
                            ),
                        )
                    })
                    .into_any_element()
            }
        };
        let memory = match &self.store {
            Some(StoreStatus::MemoryOnly(Unavailable::NoService)) => {
                Some(cx.t("feeds-key-memory-only"))
            }
            Some(StoreStatus::MemoryOnly(_)) => Some(cx.t("feeds-key-memory-locked")),
            _ => None,
        };
        field(
            cx.t("feeds-key"),
            control,
            self.key_error.map(|id| cx.t(id)),
            memory,
            "feed-key",
            cx,
        )
    }

    fn url_block(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let torznab = self.kind == FeedKind::Torznab;
        let tokens = TOKENS
            .iter()
            .enumerate()
            .filter(|(_, (p, _))| torznab || *p != Placeholder::Category)
            .map(|(i, (_, token))| {
                let me = cx.entity().downgrade();
                let token = *token;
                chip_with(
                    ("feed-token", i),
                    format!("feed-token-{}", token.trim_matches(['{', '}'])),
                    SharedString::from(token),
                    false,
                    cx,
                )
                .on_click(move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.insert_token(token, cx));
                })
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let text = self.url.read(cx).text().trim().to_owned();
        let plain = self.url_error.is_none()
            && UrlTemplate::parse(&text).is_ok_and(|t| t.transport() == Transport::LocalHttp);
        field(
            cx.t("feeds-url"),
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.sm)
                .child(self.url.clone())
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(theme.spacing.xs)
                        .children(tokens),
                ),
            self.url_error.map(|id| cx.t(id)),
            plain.then(|| cx.t("feeds-url-plain-http")),
            "feed-url",
            cx,
        )
    }

    /// The media chips: Manga and Anime, either or both.
    fn media_block(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let chips = FeedMedia::ALL.iter().map(|&media| {
            let on = self.media.contains(&media);
            // The last chip on cannot be turned off.
            let locked = on && self.media.len() == 1;
            let me = cx.entity().downgrade();
            let name = media.as_str();
            let el = div()
                .id(("feed-media", media as usize))
                .debug_selector(move || format!("feed-media-{name}:{on}"))
                .h(theme.layout.chip)
                .px(theme.spacing.md)
                .flex()
                .flex_none()
                .items_center()
                .gap(theme.spacing.sm)
                .rounded(theme.radii.chip)
                .border_1()
                .border_color(c.border_strong)
                .text_size(theme.text.caption)
                .whitespace_nowrap()
                .when(on, |d| d.bg(c.border_strong).text_color(c.text))
                .when(!on, |d| d.text_color(c.text_sub))
                .when(!locked, move |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(c.surface_raised))
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |this, cx| this.toggle_media(media, cx));
                        })
                })
                .child(check_box(on, cx))
                .child(cx.t(media_label(media)));
            crate::ui::focusable(el, &theme).into_any_element()
        });
        field(
            cx.t("feeds-media"),
            div()
                .flex()
                .flex_wrap()
                .gap(theme.spacing.sm)
                .children(chips),
            None,
            None,
            "feed-media",
            cx,
        )
    }

    fn categories_block(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if self.kind != FeedKind::Torznab || (self.offered.is_empty() && self.categories.is_empty())
        {
            return None;
        }
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let mut rows: Vec<(u32, Option<SharedString>, bool)> = self
            .offered
            .iter()
            .map(|(id, name, sub)| (*id, Some(name.clone()), *sub))
            .collect();
        for id in &self.categories {
            if !rows.iter().any(|(r, _, _)| r == id) {
                rows.push((*id, None, false));
            }
        }
        let rows = rows.into_iter().map(|(id, name, sub)| {
            let on = self.categories.contains(&id);
            let me = cx.entity().downgrade();
            let el = div()
                .id(("feed-category", id))
                .debug_selector(move || format!("feed-category-{id}:{on}"))
                .min_h(px(36.0))
                .px(theme.spacing.sm)
                .when(sub, |d| d.pl(px(30.0)))
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .rounded(theme.radii.chip)
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_raised))
                .text_size(theme.text.caption)
                .child(check_box(on, cx))
                .child(
                    div()
                        .flex_none()
                        .text_color(c.text_muted)
                        .child(SharedString::from(id.to_string())),
                )
                .when_some(name, |d, n| {
                    d.child(div().min_w_0().text_color(c.text).child(n))
                })
                .on_click(move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.toggle_category(id, cx));
                });
            crate::ui::focusable(el, &theme).into_any_element()
        });
        Some(field(
            cx.t("feeds-categories"),
            div().flex().flex_col().children(rows),
            None,
            None,
            "feed-categories",
            cx,
        ))
    }

    /// The answer reads as `read`, not the kind picked: says so, with
    /// the switch to it.
    fn mismatch_notice(&self, read: FeedKind, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let me = cx.entity().downgrade();
        let mut args = FluentArgs::new();
        args.set("kind", cx.t(kind_label(read)).to_string());
        args.set("chosen", cx.t(kind_label(self.kind)).to_string());
        let text = cx.t_args("feeds-kind-mismatch", &args);
        let mut args = FluentArgs::new();
        args.set("kind", cx.t(kind_label(read)).to_string());
        let switch = cx.t_args("feeds-kind-switch", &args);
        div()
            .debug_selector(|| "feed-kind-mismatch".into())
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(theme.text.small)
                    .text_color(c.accent)
                    .child(icon(Icon::Alert, 14.0, c.accent))
                    .child(text),
            )
            .child(ghost_button(
                "feed-kind-switch",
                switch,
                cx,
                move |_, _, cx| {
                    let _ = me.update(cx, |this, cx| this.set_kind(read, cx));
                },
            ))
            .into_any_element()
    }

    fn test_block(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let me = cx.entity().downgrade();
        let result = match &self.test {
            TestState::Idle => None,
            TestState::Running => Some(
                div()
                    .text_size(theme.text.small)
                    .text_color(c.text_muted)
                    .child(cx.t("feeds-testing"))
                    .into_any_element(),
            ),
            TestState::Failed(p) => Some(
                div()
                    .debug_selector(|| "feed-test-error".into())
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(theme.text.small)
                    .text_color(c.error)
                    .child(icon(Icon::Alert, 14.0, c.error))
                    .child(p.text(cx))
                    .into_any_element(),
            ),
            TestState::Done(r) => {
                let mismatch = read_as(self.kind, r);
                let caps_error = match &r.caps {
                    Some(Err(e)) if mismatch.is_none() && self.kind == FeedKind::Torznab => {
                        Some(super::search_problem(e).text(cx))
                    }
                    _ => None,
                };
                let notice = mismatch.map(|read| self.mismatch_notice(read, cx));
                Some(
                    div()
                        .debug_selector(|| "feed-test-report".into())
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.sm)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(theme.spacing.xs)
                                .children(report_tags(r, cx)),
                        )
                        .children(r.sample.iter().enumerate().map(|(i, title)| {
                            div()
                                .debug_selector(move || format!("feed-test-title-{i}"))
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(theme.text.caption)
                                .text_color(c.text_sub)
                                .child(SharedString::from(title.clone()))
                        }))
                        .children(notice)
                        .when_some(caps_error, |d, e| {
                            d.child(
                                div()
                                    .debug_selector(|| "feed-caps-error".into())
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(theme.text.small)
                                    .text_color(c.accent)
                                    .child(icon(Icon::Alert, 14.0, c.accent))
                                    .child(cx.t("feeds-caps-error"))
                                    .child(e),
                            )
                        })
                        .into_any_element(),
                )
            }
        };
        div()
            .debug_selector(|| "feed-test".into())
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(c.border)
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(div().flex_1().min_w_0().child(self.query.clone()))
                    .child(ghost_button(
                        "feed-run-test",
                        cx.t("feeds-test"),
                        cx,
                        move |_, _, cx| {
                            let _ = me.update(cx, Self::run_test);
                        },
                    )),
            )
            .children(result)
    }

    fn footer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (remove, cancel, save) = (
            cx.entity().downgrade(),
            cx.entity().downgrade(),
            cx.entity().downgrade(),
        );
        let editing = self.feed.is_some();
        div()
            .flex_none()
            .px(px(22.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.sm)
            .when(editing, |d| {
                let label = cx.t(if self.confirm_remove {
                    "feeds-remove-confirm"
                } else {
                    "feeds-remove"
                });
                d.child(div().debug_selector(|| "feed-remove".into()).child(button(
                    "feed-remove",
                    label,
                    self.confirm_remove,
                    cx,
                    move |_, _, cx| {
                        let _ = remove.update(cx, Self::remove);
                    },
                )))
            })
            .child(
                div()
                    .debug_selector(|| "feed-editor-error".into())
                    .flex_1()
                    .min_w(px(120.0))
                    .text_size(theme.text.small)
                    .text_color(c.error)
                    .children(self.error.map(|p| p.text(cx))),
            )
            .child(ghost_button(
                "feed-cancel",
                cx.t("dialog-cancel"),
                cx,
                move |_, _, cx| {
                    let _ = cancel.update(cx, Self::close);
                },
            ))
            .child(primary_button(
                "feed-save",
                cx.t("feeds-save"),
                cx,
                move |_, _, cx| {
                    let _ = save.update(cx, Self::save);
                },
            ))
    }
}

impl FeedEditor {
    /// The fields, top to bottom.
    fn body(&self, cx: &mut Context<Self>) -> gpui::Div {
        let me = cx.entity().downgrade();
        let kinds: Vec<(&'static str, SharedString)> = KINDS
            .iter()
            .map(|k| {
                let id = match k {
                    FeedKind::Rss => "feed-kind-rss",
                    FeedKind::Atom => "feed-kind-atom",
                    FeedKind::Torznab => "feed-kind-torznab",
                };
                (id, cx.t(kind_label(*k)))
            })
            .collect();
        let picked = KINDS.iter().position(|k| *k == self.kind).unwrap_or(0);
        let kind_me = me.clone();
        let kind = segmented(&kinds, picked, cx, move |ix, cx| {
            let _ = kind_me.update(cx, |this, cx| this.set_kind(KINDS[ix], cx));
        });
        let enabled = self.enabled;
        let enable_me = me;
        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .pb(px(4.0))
            .child(field(
                cx.t("feeds-name"),
                self.name.clone(),
                self.name_error.map(|id| cx.t(id)),
                None,
                "feed-name",
                cx,
            ))
            .child(field(
                cx.t("feeds-kind"),
                div().flex().child(kind),
                None,
                None,
                "feed-kind",
                cx,
            ))
            .child(self.url_block(cx))
            .child(self.media_block(cx))
            .child(self.key_block(cx))
            .children(self.categories_block(cx))
            .child(switch_row(
                "feed-enabled",
                cx.t("feeds-enabled"),
                enabled,
                true,
                cx,
                move |_, _, cx| {
                    let _ = enable_me.update(cx, |this, cx| this.set_enabled(!enabled, cx));
                },
            ))
            .child(self.test_block(cx))
    }
}

impl Render for FeedEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let close = cx.entity().downgrade();
        let title = cx.t(if self.feed.is_some() {
            "feeds-edit-title"
        } else {
            "feeds-add-title"
        });
        let body = self.body(cx);
        let tall = (window.viewport_size().height - px(80.0)).max(px(240.0));
        let body = smooth_scroll(
            &self.scroll,
            div()
                .id("feed-editor-body")
                .debug_selector(|| "feed-editor-body".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(self.scroll.handle())
                .px(px(22.0))
                .child(body),
        );
        let body = scrollbar::scrollbar("feed-editor-body", self.scroll.handle(), body);
        crate::ui::focus_trap(div().id("feed-editor"), &self.trap)
            .debug_selector(|| "feed-editor".into())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.close(cx);
                    cx.stop_propagation();
                }
            }))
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
                    .flex_none()
                    .px(px(22.0))
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(
                        div()
                            .debug_selector(|| "feed-editor-title".into())
                            .flex_1()
                            .text_size(theme.text.title)
                            .font_weight(theme.weights.bold)
                            .child(title),
                    )
                    .child(
                        action_button(
                            "feed-close",
                            icon(Icon::Close, 16.0, c.text_sub),
                            ButtonKind::Ghost,
                            cx,
                        )
                        .debug_selector(|| "feed-close".into())
                        .on_click(move |_, _, cx| {
                            let _ = close.update(cx, Self::close);
                        }),
                    ),
            )
            .child(body)
            .child(self.footer(cx))
    }
}
