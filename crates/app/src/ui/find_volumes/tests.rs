// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use parser::matching::Ownership;
use sources::{SearchError, fake::release};
use tracker::secret::Unavailable;

use super::*;
use crate::{
    feeds::find::tests::{Feeds, KEYED, PLAIN, library, titles},
    i18n::I18n,
    prefs::Prefs,
    settings::SettingsStore,
};

/// The panel over the window, as the root shows it.
struct Host {
    panel: Entity<FindVolumes>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        crate::ui::with_focus_keys(div())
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
                    .child(self.panel.clone()),
            )
    }
}

struct Panel<'a> {
    view: Entity<FindVolumes>,
    events: Rc<RefCell<Vec<FindEvent>>>,
    cx: &'a mut VisualTestContext,
}

fn globals(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
}

/// The panel for "Example Manga", over `feeds`, with `store` and `local`
/// giving what is on disk; nothing has run yet.
fn open_unparked<'a>(
    feeds: &Feeds,
    store: Option<Store>,
    local: Option<WorkId>,
    cx: &'a mut TestAppContext,
) -> Panel<'a> {
    globals(cx);
    let service = feeds.service.clone();
    let events: Rc<RefCell<Vec<FindEvent>>> = Rc::default();
    let seen = events.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let request = OpenFindVolumes {
            title: "Example Manga".into(),
            titles: titles("Example Manga"),
            local,
        };
        let panel = cx.new(|cx| FindVolumes::new(request, service, store, window, cx));
        cx.subscribe(&panel, move |_, _, e: &FindEvent, _| {
            seen.borrow_mut().push(e.clone());
        })
        .detach();
        Host { panel }
    });
    cx.simulate_resize(size(px(1280.0), px(900.0)));
    let panel = host.read_with(cx, |h, _| h.panel.clone());
    Panel {
        view: panel,
        events,
        cx,
    }
}

fn open<'a>(
    feeds: &Feeds,
    store: Option<Store>,
    local: Option<WorkId>,
    cx: &'a mut TestAppContext,
) -> Panel<'a> {
    let p = open_unparked(feeds, store, local, cx);
    p.cx.run_until_parked();
    p
}

/// Selectors made at run time, for the window's lookup.
fn leak(selector: &str) -> &'static str {
    Box::leak(selector.to_owned().into_boxed_str())
}

impl Panel<'_> {
    fn drawn(&mut self, selector: &str) -> bool {
        self.cx.debug_bounds(leak(selector)).is_some()
    }

    fn click(&mut self, selector: &str) {
        let at = self
            .cx
            .debug_bounds(leak(selector))
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_click(at.center(), Modifiers::none());
        self.cx.run_until_parked();
    }

    fn groups(&mut self) -> Rc<Vec<Group>> {
        self.view.update(self.cx, |p, _| p.groups())
    }

    fn frames(&mut self) -> usize {
        self.view.read_with(self.cx, |p, _| p.frames())
    }
}

#[gpui::test]
fn results_are_grouped_with_what_the_library_has(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = library(dir.path(), &["v01", "v02"]);
    let feeds = Feeds::new();
    let (a_id, a) = feeds.add("Feed A", PLAIN);
    let (_, b) = feeds.add("Feed B", PLAIN);
    a.put([
        release("x", "Example Manga v01-02", 9),
        release("x", "Example Manga v02-04", 3),
        release("x", "Example Manga v05", 4),
    ]);
    b.put([release("x", "Example Manga v01-02 (Digital)", 20)]);
    let mut p = open(&feeds, Some(store), Some(work), cx);

    assert!(p.drawn("find-feed-0") && p.drawn("find-feed-1"));
    let groups = p.groups();
    let owned: Vec<_> = groups.iter().map(|g| g.comparison.ownership).collect();
    assert_eq!(
        owned,
        [Ownership::Owned, Ownership::PartlyNew, Ownership::New]
    );
    for gi in 0..3 {
        assert!(p.drawn(&format!("find-group-{gi}")), "group {gi}");
        assert!(p.drawn(&format!("find-owned-{gi}")), "badge {gi}");
    }
    assert!(!p.drawn("find-weak"), "no weak match: no toggle");

    // Volumes 1 and 2 come from two feeds: one group, folded.
    assert_eq!(groups[0].items.len(), 2);
    assert!(!p.drawn("find-items-0"));
    p.click("find-expand-0");
    assert!(p.drawn("find-items-0"));
    assert!(p.drawn("find-item-0-1"));
    assert!(
        !p.drawn("find-expand-1"),
        "a group of one has nothing to open"
    );

    // The group's button picks its best release.
    p.click("find-pick-2");
    let events = p.events.borrow().clone();
    let [FindEvent::Pick(pick)] = events.as_slice() else {
        panic!("one pick: {events:?}");
    };
    assert_eq!(pick.feed, a_id);
    assert_eq!(pick.release.item.title, "Example Manga v05");
}

#[gpui::test]
fn weak_matches_wait_behind_a_toggle_with_their_count(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01", 1),
        release("x", "Example Manga Side Story v01", 2),
        release("x", "Example Manga Gaiden v03", 3),
        // Too far from the work: dropped, never shown.
        release(
            "x",
            "Example Manga Another Entirely Different Long Story v09",
            4,
        ),
    ]);
    let mut p = open(&feeds, None, None, cx);
    assert_eq!(p.view.read_with(p.cx, |v, _| v.results().weak()), 2);
    assert_eq!(p.groups().len(), 1);
    assert!(p.drawn("find-weak"));

    p.click("find-weak");
    let shown: usize = p.groups().iter().map(|g| g.items.len()).sum();
    assert_eq!(shown, 3, "the dropped one stays out");
    p.click("find-weak");
    assert_eq!(p.groups().len(), 1);
}

#[gpui::test]
fn each_feed_says_how_it_went_in_our_words(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, ok) = feeds.add("Works", PLAIN);
    let (_, slow) = feeds.add("Times out", PLAIN);
    let (_, keyed) = feeds.add("Keyed", KEYED);
    ok.put([release("x", "Example Manga v01", 1)]);
    slow.set_error(Some(SearchError::Timeout));
    keyed.put([release("x", "Example Manga v02", 2)]);
    feeds.keyring.go_down(Some(Unavailable::Locked));
    let mut p = open(&feeds, None, None, cx);

    assert!(!p.drawn("find-feed-error-0"));
    assert!(p.drawn("find-feed-error-1"));
    assert!(p.drawn("find-feed-error-2"));
    let states = p.view.read_with(p.cx, |v, _| {
        v.results()
            .feeds
            .clone()
            .unwrap()
            .into_iter()
            .map(|r| r.state)
            .collect::<Vec<_>>()
    });
    p.cx.update(|_, cx| {
        let FeedState::Failed(timeout) = &states[1] else {
            panic!("{states:?}");
        };
        assert_eq!(failure_text(timeout, cx), cx.t("feeds-test-error-timeout"));
        let FeedState::Failed(locked) = &states[2] else {
            panic!("{states:?}");
        };
        assert_eq!(failure_text(locked, cx), cx.t("find-key-locked"));
    });
    // The feed that answered still gives its release.
    assert_eq!(p.groups().len(), 1);
}

#[gpui::test]
fn with_no_feed_there_is_one_line_and_add_feed(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let mut p = open(&feeds, None, None, cx);
    assert!(p.drawn("find-no-feeds"));
    assert!(!p.drawn("find-feeds"));
    p.click("find-add-feed");
    assert_eq!(p.events.borrow().as_slice(), [FindEvent::AddFeed]);
}

#[gpui::test]
fn with_nothing_found_there_is_one_line(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Other Story v01", 1)]);
    let mut p = open(&feeds, None, None, cx);
    assert!(p.drawn("find-nothing"));
    assert!(p.drawn("find-feed-0"));
}

#[gpui::test]
fn another_title_searches_again(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01", 1),
        release("x", "Sample Synonym v02", 2),
    ]);
    let mut p = open(&feeds, None, None, cx);
    assert_eq!(a.queries()[0].text, "Example Manga");
    p.click("find-titles");
    p.click("find-titles-option-1");
    let asked: Vec<_> = a.queries().into_iter().map(|q| q.text).collect();
    assert_eq!(asked, ["Example Manga", "Sample Synonym"]);
    // A synonym is one of the work's titles: its release matches too.
    assert_eq!(p.groups().len(), 1);
    let field = p.view.read_with(p.cx, |v, _| v.query_field().clone());
    assert_eq!(
        field.read_with(p.cx, |f, _| f.text().to_owned()),
        "Sample Synonym"
    );
}

#[gpui::test]
fn stopping_drops_a_search_that_has_not_answered(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Example Manga v01", 1)]);
    let p = open(&feeds, None, None, cx);
    assert_eq!(a.queries().len(), 1);
    // Search again, and leave before anything answered.
    p.view.update(p.cx, |v, cx| {
        v.search(cx);
        v.stop();
    });
    p.cx.run_until_parked();
    assert_eq!(a.queries().len(), 1, "the feeds were not asked again");
    assert_eq!(
        p.view.read_with(p.cx, |v, _| v.results().clone()),
        Results::default()
    );
}

#[gpui::test]
fn escape_and_the_close_button_close(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let mut p = open(&feeds, None, None, cx);
    p.click("find-close");
    p.cx.simulate_keystrokes("escape");
    assert_eq!(
        p.events.borrow().as_slice(),
        [FindEvent::Close, FindEvent::Close]
    );
}

#[gpui::test]
fn the_panel_draws_nothing_while_idle(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Example Manga v01", 1)]);
    let mut p = open(&feeds, None, None, cx);
    let before = p.frames();
    p.cx.executor().advance_clock(Duration::from_secs(30));
    p.cx.run_until_parked();
    assert_eq!(p.frames(), before);
}

#[gpui::test]
fn it_is_centred_and_does_not_stretch(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let p = open(&feeds, None, None, cx);
    let wide = p.cx.debug_bounds("find-volumes").unwrap();
    assert_eq!(wide.size.width, px(PANEL_MAX));
    let mid = wide.origin.x + wide.size.width / 2.0;
    assert!((mid - px(640.0)).abs() < px(1.0), "centred: {mid:?}");
    p.cx.simulate_resize(size(px(480.0), px(700.0)));
    p.cx.run_until_parked();
    let narrow = p.cx.debug_bounds("find-volumes").unwrap();
    assert!(narrow.size.width < px(480.0));
}
