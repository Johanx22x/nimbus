// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, px, size};
use sources::{
    SearchError,
    fake::release,
    feed::{Caps, CapsCategory, FeedError as ParseError, SearchCapability},
};

use super::*;
use crate::{
    account::Account,
    feeds::{
        FeedsStore,
        service::tests::{KEY, Rig, fake_service},
    },
    i18n::I18n,
    links::LinkInbox,
    prefs::Prefs,
    services::Services,
    settings::SettingsStore,
    ui::{
        folders::FoldersView,
        login::LoginView,
        settings::{Section, SettingsView},
    },
};

const KEYED: &str = "https://feed.example.test/api?t=search&q={query}&apikey={apikey}";
const PLAIN: &str = "https://feed.example.test/rss?q={query}";

struct Screen<'a> {
    feeds: Entity<FeedsView>,
    cx: &'a mut VisualTestContext,
}

fn open<'a>(rig: &Rig, cx: &'a mut TestAppContext) -> Screen<'a> {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
    let service = rig.service.clone();
    let services = cx.new(|_| Services::detached());
    let (settings, cx) = cx.add_window_view(move |_, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account, services.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let feeds = cx.new(|cx| FeedsView::new(service, cx));
        SettingsView::new(services, login, folders, feeds, cx)
    });
    cx.simulate_resize(size(px(1280.0), px(900.0)));
    settings.update(cx, |s, cx| s.show(Section::Feeds, cx));
    cx.run_until_parked();
    let feeds = settings.read_with(cx, |s, _| s.feeds().clone());
    Screen { feeds, cx }
}

impl Screen<'_> {
    fn drawn(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        let at = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_click(at.center(), Modifiers::none());
        self.cx.run_until_parked();
    }

    fn editor(&mut self) -> Entity<FeedEditor> {
        self.feeds
            .read_with(self.cx, |f, _| f.editor().cloned())
            .expect("the editor is open")
    }

    fn editor_open(&mut self) -> bool {
        self.feeds.read_with(self.cx, |f, _| f.editor().is_some())
    }

    fn type_in(&mut self, field: fn(&FeedEditor) -> &Entity<TextFieldOf>, text: &str) {
        let editor = self.editor();
        let field = editor.read_with(self.cx, |e, _| field(e).clone());
        field.update(self.cx, |f, cx| {
            f.clear(cx);
            f.insert(text, cx);
        });
        self.cx.run_until_parked();
    }

    fn feeds(&mut self) -> Vec<crate::feeds::Feed> {
        self.feeds
            .read_with(self.cx, |f, _| f.snapshot().map(|s| s.feeds.clone()))
            .unwrap_or_default()
    }

    fn with_editor<T>(&mut self, f: impl FnOnce(&FeedEditor) -> T) -> T {
        let editor = self.editor();
        editor.read_with(self.cx, |e, _| f(e))
    }
}

type TextFieldOf = crate::ui::input::TextField;

fn name(e: &FeedEditor) -> &Entity<TextFieldOf> {
    e.name_field()
}
fn url(e: &FeedEditor) -> &Entity<TextFieldOf> {
    e.url_field()
}
fn key(e: &FeedEditor) -> &Entity<TextFieldOf> {
    e.key_field()
}
fn query(e: &FeedEditor) -> &Entity<TextFieldOf> {
    e.query_field()
}

/// Adds a feed through the editor, as the user would.
fn add(s: &mut Screen<'_>, feed_name: &str, address: &str, api_key: Option<&str>) {
    s.click("feeds-add");
    s.type_in(name, feed_name);
    s.type_in(url, address);
    if let Some(k) = api_key {
        s.type_in(key, k);
    }
    s.click("feed-save");
}

#[gpui::test]
fn with_no_feed_there_is_a_title_and_add(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    assert!(s.drawn("feeds-empty"));
    assert!(s.drawn("feeds-add"));
    assert!(!s.drawn("feeds-list"));
    assert!(!s.drawn("feeds-file-problem"));
}

#[gpui::test]
fn a_feed_is_added_and_its_key_goes_to_the_keyring_only(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    s.click("feeds-add");
    assert!(s.drawn("feed-editor"));
    s.click("feed-kind-torznab");
    add_fields(&mut s, "My indexer", KEYED, Some(KEY));
    s.click("feed-save");
    assert!(!s.editor_open(), "closed once saved");
    let feeds = s.feeds();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].name(), "My indexer");
    assert_eq!(feeds[0].kind(), FeedKind::Torznab);
    assert!(s.drawn("feed-name-0"));
    assert_eq!(rig.keyring.stored(), [KEY]);
    let file = std::fs::read_to_string(&rig.path).unwrap();
    assert!(!file.contains("FICTIONAL"), "{file}");
    assert!(file.contains("{apikey}"), "{file}");

    // Edited again, the key is saved and never shown back.
    s.click("feed-edit-0");
    assert_eq!(
        s.with_editor(FeedEditor::key_state),
        editor::KeyState::Saved
    );
    assert!(s.drawn("feed-key-saved"));
    let typed = s.with_editor(|e| e.key_field().clone());
    assert_eq!(typed.read_with(s.cx, |f, _| f.text().to_owned()), "");
    s.click("feed-key-replace");
    s.type_in(key, "FICTIONAL-replaced");
    s.click("feed-save");
    assert_eq!(rig.keyring.stored(), ["FICTIONAL-replaced"]);
    assert_eq!(s.feeds().len(), 1, "edited in place");
}

fn add_fields(s: &mut Screen<'_>, feed_name: &str, address: &str, api_key: Option<&str>) {
    s.type_in(name, feed_name);
    s.type_in(url, address);
    if let Some(k) = api_key {
        s.type_in(key, k);
    }
}

#[gpui::test]
fn the_editor_says_what_is_wrong_under_each_field(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    s.click("feeds-add");

    // Plain http to a public host, as it is typed.
    s.type_in(url, "http://feed.example.test/rss?q={query}");
    assert_eq!(
        s.with_editor(FeedEditor::url_error),
        Some("feeds-url-error-plain-http")
    );
    assert!(s.drawn("feed-url-error"));
    s.type_in(url, "https://feed.example.test/rss?apikey=FICTIONAL");
    assert_eq!(
        s.with_editor(FeedEditor::url_error),
        Some("feeds-url-error-key")
    );
    s.type_in(url, "https://feed.example.test/rss?q={nope}");
    assert_eq!(
        s.with_editor(FeedEditor::url_error),
        Some("feeds-url-error-placeholder")
    );

    // {category} only for Torznab.
    s.type_in(
        url,
        "https://feed.example.test/api?q={query}&cat={category}",
    );
    assert_eq!(
        s.with_editor(FeedEditor::url_error),
        Some("feeds-url-error-category")
    );
    s.click("feed-kind-torznab");
    assert_eq!(s.with_editor(FeedEditor::url_error), None);

    // A local feed over plain http is allowed, with the warning.
    s.type_in(url, "http://192.168.1.20:9117/api?q={query}");
    assert_eq!(s.with_editor(FeedEditor::url_error), None);
    assert!(s.drawn("feed-url-warning"));

    // Save with no name, and a key with a space in it.
    s.type_in(key, "FICTIONAL key");
    s.click("feed-save");
    assert_eq!(
        s.with_editor(FeedEditor::name_error),
        Some("feeds-name-error-empty")
    );
    assert_eq!(
        s.with_editor(FeedEditor::key_error),
        Some("feeds-key-error-invalid")
    );
    assert!(s.drawn("feed-name-error"));
    assert!(s.drawn("feed-key-error"));

    // An address that needs a key, and none.
    s.type_in(name, "My indexer");
    s.type_in(key, "");
    s.type_in(url, KEYED);
    s.click("feed-save");
    assert_eq!(
        s.with_editor(FeedEditor::key_error),
        Some("feeds-key-error-needed")
    );
    assert!(s.editor_open());
    assert_eq!(s.feeds(), []);
    assert!(!rig.path.exists(), "nothing was written");

    // Escape closes without a change.
    s.cx.simulate_keystrokes("escape");
    s.cx.run_until_parked();
    assert!(!s.editor_open());
}

fn caps() -> Caps {
    Caps {
        server_title: None,
        limits: None,
        searches: vec![SearchCapability {
            mode: "book-search".into(),
            available: true,
            params: vec!["q".into()],
        }],
        categories: vec![CapsCategory {
            id: 7000,
            name: "Books".into(),
            subcategories: vec![CapsCategory {
                id: 7030,
                name: "Comics".into(),
                subcategories: Vec::new(),
            }],
        }],
        truncated: false,
    }
}

#[gpui::test]
fn a_test_shows_what_came_back_and_offers_the_indexers_categories(cx: &mut TestAppContext) {
    let rig = fake_service();
    rig.feed.put([
        release("any", "Example Manga v01", 1),
        release("any", "Example Manga v02", 2),
        release("any", "Other Story v01", 3),
    ]);
    rig.feed.set_caps(Some(Ok(caps())));
    let mut s = open(&rig, cx);
    s.click("feeds-add");
    s.click("feed-kind-torznab");
    add_fields(&mut s, "My indexer", KEYED, Some(KEY));
    s.type_in(query, "example manga");
    s.click("feed-run-test");
    let editor::TestState::Done(report) = s.with_editor(|e| e.test_state().clone()) else {
        panic!("the test answered");
    };
    assert_eq!(report.kept, 2);
    assert_eq!(rig.feed.queries()[0].text, "example manga");
    assert!(s.drawn("feed-test-report"));
    assert!(s.drawn("feed-test-title-0"));
    assert!(s.drawn("feed-test-title-1"));
    assert!(!s.drawn("feed-test-title-2"));
    // The typed key reached the feed; the file was not touched.
    let config = rig.configs.lock().unwrap().pop().unwrap();
    assert_eq!(
        config.api_key.as_ref().map(crate::feeds::ApiKey::expose),
        Some(KEY)
    );
    assert!(!rig.path.exists());

    // The indexer's categories are now the ones to pick.
    assert!(s.drawn("feed-category-7000:false"));
    s.click("feed-category-7030:false");
    assert_eq!(s.with_editor(|e| e.categories().to_vec()), [7030]);
    assert!(s.drawn("feed-category-7030:true"));
    s.click("feed-save");
    assert_eq!(s.feeds()[0].categories(), [7030]);
}

#[gpui::test]
fn errors_are_said_in_our_words_never_the_servers(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    add(&mut s, "My feed", PLAIN, None);
    assert_eq!(s.feeds().len(), 1);
    let id = s.feeds()[0].id().clone();
    let server = "FICTIONAL server text";
    rig.feed.fail_next(SearchError::Feed(ParseError::Indexer {
        code: "100".into(),
        description: server.into(),
    }));
    s.click("feed-test-0");
    let shown = s.feeds.read_with(s.cx, |f, _| f.row_test(&id).cloned());
    let Some(RowTest::Failed(problem)) = shown else {
        panic!("the row shows the failure: {shown:?}");
    };
    assert_eq!(problem.id, "feeds-test-error-indexer");
    let text = s.cx.update(|_, cx| problem.text(cx));
    assert!(!text.contains(server) && !text.contains("100"), "{text}");
    assert!(s.drawn("feed-outcome-0"));

    // A refusal says its status, and nothing else from the server.
    rig.feed.fail_next(SearchError::Unauthorized(403));
    s.click("feed-test-0");
    let shown = s.feeds.read_with(s.cx, |f, _| f.row_test(&id).cloned());
    let Some(RowTest::Failed(problem)) = shown else {
        panic!("the row shows the failure: {shown:?}");
    };
    let text = s.cx.update(|_, cx| problem.text(cx));
    assert!(text.contains("403"), "{text}");

    // And a working feed shows its counts.
    rig.feed.put([release("any", "Example Manga v01", 1)]);
    s.click("feed-test-0");
    let shown = s.feeds.read_with(s.cx, |f, _| f.row_test(&id).cloned());
    assert!(
        matches!(&shown, Some(RowTest::Done(r)) if r.kept == 1),
        "{shown:?}"
    );
}

#[gpui::test]
fn removing_asks_first_then_takes_the_key_too(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    s.click("feeds-add");
    s.click("feed-kind-torznab");
    add_fields(&mut s, "My indexer", KEYED, Some(KEY));
    s.click("feed-save");
    assert_eq!(rig.keyring.stored(), [KEY]);

    s.click("feed-edit-0");
    s.click("feed-remove");
    assert!(
        s.with_editor(FeedEditor::confirming_remove),
        "the first press asks"
    );
    assert_eq!(s.feeds().len(), 1);
    assert_eq!(FeedsStore::load(rig.path.clone()).feeds().len(), 1);
    s.click("feed-remove");
    assert!(!s.editor_open());
    assert_eq!(s.feeds(), []);
    assert!(s.drawn("feeds-empty"));
    assert_eq!(rig.keyring.stored(), Vec::<String>::new());
    assert_eq!(FeedsStore::load(rig.path.clone()).feeds(), []);
}

#[gpui::test]
fn a_feed_can_be_turned_off(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    add(&mut s, "My feed", PLAIN, None);
    s.click("feed-edit-0");
    s.click("feed-enabled:true");
    s.click("feed-save");
    assert!(!s.feeds()[0].enabled());
    assert!(!FeedsStore::load(rig.path.clone()).feeds()[0].enabled());
}

#[gpui::test]
fn the_list_draws_nothing_while_idle(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    add(&mut s, "My feed", PLAIN, None);
    add(&mut s, "Other feed", PLAIN, None);
    let frames = |s: &mut Screen<'_>| s.feeds.read_with(s.cx, |f, _| f.frames);
    let before = frames(&mut s);
    assert!(before > 0, "the list was drawn");
    s.click("feed-test-0");
    let settled = frames(&mut s);
    assert!(settled > before, "a test's answer is drawn");
    for _ in 0..10 {
        s.cx.executor().advance_clock(Duration::from_secs(3));
        s.cx.run_until_parked();
    }
    assert_eq!(frames(&mut s), settled, "no frame without a change");
}

#[gpui::test]
fn a_locked_keyring_is_said_and_does_not_block_a_save(cx: &mut TestAppContext) {
    let rig = fake_service();
    let mut s = open(&rig, cx);
    s.click("feeds-add");
    s.click("feed-kind-torznab");
    add_fields(&mut s, "My indexer", KEYED, Some(KEY));
    s.click("feed-save");
    rig.keyring
        .go_down(Some(tracker::secret::Unavailable::Locked));

    s.click("feed-edit-0");
    assert_eq!(
        s.with_editor(FeedEditor::key_error),
        Some("feeds-key-error-unavailable"),
        "the keyring is the problem, not the key"
    );
    s.type_in(name, "Renamed");
    s.click("feed-save");
    assert!(!s.editor_open(), "saved: the key may well be there");
    assert_eq!(s.feeds()[0].name(), "Renamed");
    rig.keyring.go_down(None);
    assert_eq!(rig.keyring.stored(), [KEY], "the key was kept");
}
