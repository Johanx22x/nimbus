// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use parser::matching::Ownership;
use sources::{SearchError, fake::release};
use tracker::secret::Unavailable;

use super::*;
use crate::{
    feeds::find::tests::{Feeds, KEYED, PLAIN, library, link, titles},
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
        cx.bind_keys(crate::shell::key_bindings());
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
    let request = OpenFindVolumes {
        title: "Example Manga".into(),
        titles: titles("Example Manga"),
        local,
        remote: None,
        from: None,
    };
    open_request(feeds, request, store, cx)
}

/// The panel for `request` over `feeds`, with `store` (its links under the
/// tracker "fake") giving what is on disk; nothing has run yet.
fn open_request<'a>(
    feeds: &Feeds,
    request: OpenFindVolumes,
    store: Option<Store>,
    cx: &'a mut TestAppContext,
) -> Panel<'a> {
    globals(cx);
    let service = feeds.service.clone();
    let events: Rc<RefCell<Vec<FindEvent>>> = Rc::default();
    let seen = events.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let tracker = Some(domain::tracker::TrackerKey::new("fake").unwrap());
        let panel = cx.new(|cx| FindVolumes::new(request, service, store, tracker, window, cx));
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

    /// Presses and lets go of `key`, as Enter on a button takes.
    fn press(&mut self, key: &'static str) {
        self.cx.simulate_keystrokes(key);
        self.cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
        });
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
fn many_feeds_scroll_above_the_list(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let fakes: Vec<_> = (0..14)
        .map(|i| feeds.add(&format!("Feed {i}"), PLAIN).1)
        .collect();
    for (i, fake) in fakes.iter().enumerate() {
        let n = u8::try_from(i).unwrap();
        fake.put([release("x", &format!("Example Manga v{:02}", i + 1), n)]);
    }
    let mut p = open(&feeds, None, None, cx);
    let shown = p.cx.debug_bounds("find-feeds").expect("the feed rows");
    assert!(
        shown.size.height <= px(FEEDS_MAX),
        "held to {FEEDS_MAX}: {shown:?}"
    );
    let first = p.cx.debug_bounds("find-feed-0").unwrap();
    let last = p.cx.debug_bounds("find-feed-13").unwrap();
    assert!(
        last.bottom() > shown.bottom(),
        "the rest is below, scrolled to"
    );
    // The list still has its room under them.
    assert!(p.drawn("find-group-0"));

    p.cx.simulate_event(gpui::ScrollEvent {
        position: shown.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-400.0))),
        ..Default::default()
    });
    p.cx.run_until_parked();
    p.cx.executor().advance_clock(Duration::from_secs(1));
    p.cx.run_until_parked();
    let moved = p.cx.debug_bounds("find-feed-0").unwrap();
    assert!(moved.top() < first.top(), "{moved:?} after {first:?}");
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
    assert!(!p.drawn("find-item-0-0"));
    p.click("find-expand-0");
    assert!(p.drawn("find-item-0-0"));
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
fn escape_in_the_query_closes(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let p = open(&feeds, None, None, cx);
    // The query has focus as the panel opens.
    let field = p.view.read_with(p.cx, |v, _| v.query_field().clone());
    p.cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(field.read(cx), cx);
        assert!(focus.is_focused(window));
    });
    p.cx.simulate_keystrokes("escape");
    assert_eq!(p.events.borrow().as_slice(), [FindEvent::Close]);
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

#[gpui::test]
fn a_tracker_entry_shows_what_its_linked_work_has(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = library(dir.path(), &["v01", "v02"]);
    link(&store, work, "6");
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01-02", 9),
        release("x", "Example Manga v03", 3),
    ]);
    // The page of the entry: no local work named, only the entry.
    let request = OpenFindVolumes {
        title: "Example Manga".into(),
        titles: titles("Example Manga"),
        local: None,
        remote: Some(tracker::sync::WorkKey {
            kind: tracker::MediaKind::Manga,
            id: tracker::RemoteId(6),
        }),
        from: None,
    };
    let mut p = open_request(&feeds, request, Some(store), cx);
    p.cx.run_until_parked();
    let owned: Vec<_> = p.groups().iter().map(|g| g.comparison.ownership).collect();
    assert_eq!(owned, [Ownership::Owned, Ownership::New]);
}

#[gpui::test]
fn a_new_search_never_shows_what_the_old_one_found(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01", 1),
        release("x", "Sample Synonym v02", 2),
    ]);
    let mut p = open_unparked(&feeds, None, None, cx);
    // The first search is still to run when another title is searched.
    let field = p.view.read_with(p.cx, |v, _| v.query_field().clone());
    p.view.update(p.cx, |v, cx| {
        field.update(cx, |f, cx| {
            f.clear(cx);
            f.insert("Sample Synonym", cx);
        });
        v.search(cx);
    });
    p.cx.run_until_parked();
    let titles: Vec<String> = p.view.read_with(p.cx, |v, _| {
        v.results()
            .found
            .iter()
            .map(|f| f.release.item.title.clone())
            .collect()
    });
    assert_eq!(titles, ["Sample Synonym v02"]);
    let asked: Vec<_> = a.queries().into_iter().map(|q| q.text).collect();
    assert_eq!(asked.last().map(String::as_str), Some("Sample Synonym"));
    assert_eq!(p.groups().len(), 1);
}

#[gpui::test]
fn the_same_query_again_does_not_search_twice(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Example Manga v01", 1)]);
    let mut p = open(&feeds, None, None, cx);
    assert_eq!(a.queries().len(), 1);
    // Search, and Enter pressed again while it runs: the one search goes
    // on.
    let started = p.view.update(p.cx, |v, cx| {
        v.search(cx);
        v.search(cx);
        v.started
    });
    assert_eq!(started, 2, "the panel's own search, then one more");
    p.cx.run_until_parked();
    assert_eq!(a.queries().len(), 2);
    // Once it is done, the same query searches again.
    p.view.update(p.cx, FindVolumes::search);
    p.cx.run_until_parked();
    assert_eq!(a.queries().len(), 3);
    assert_eq!(p.groups().len(), 1);
}

/// Feeds with `per_feed` releases each, of chapters no two share.
fn many(feeds: &Feeds, count: usize, per_feed: usize) {
    for f in 0..count {
        let (_, a) = feeds.add(&format!("Feed {f}"), PLAIN);
        a.put((0..per_feed).map(|i| {
            let n = f * per_feed + i + 1;
            release("x", &format!("Example Manga c{n:04}"), 1)
        }));
    }
}

#[gpui::test]
fn thousands_of_releases_draw_only_the_rows_in_view(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    many(&feeds, 4, 500);
    let mut p = open(&feeds, None, None, cx);
    let groups = p.groups().len();
    assert_eq!(groups, 2000);
    let drawn = (0..groups)
        .filter(|gi| p.drawn(&format!("find-group-{gi}")))
        .count();
    assert!(drawn > 0 && drawn < 20, "{drawn} rows drawn");
    // Drawing again is as cheap as a short list.
    let before = p.frames();
    let started = std::time::Instant::now();
    p.view.update(p.cx, |_, cx| cx.notify());
    p.cx.run_until_parked();
    assert_eq!(p.frames(), before + 1);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "a frame took {:?}",
        started.elapsed()
    );
}

#[gpui::test]
fn tab_walks_every_group_past_the_rows_in_view(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    many(&feeds, 1, 40);
    let mut p = open(&feeds, None, None, cx);
    assert!(!p.drawn("find-group-30"));
    // Focus on the first group's button, then Tab on and on.
    p.click("find-pick-0");
    p.events.borrow_mut().clear();
    for _ in 0..30 {
        p.cx.simulate_keystrokes("tab");
    }
    p.cx.run_until_parked();
    assert!(p.drawn("find-group-30"), "scrolled to the focused row");
    p.press("enter");
    let events = p.events.borrow().clone();
    let [FindEvent::Pick(pick)] = events.as_slice() else {
        panic!("one pick: {events:?}");
    };
    let groups = p.groups();
    let best = p.view.read_with(p.cx, |v, _| {
        v.results().found[groups[30].best()]
            .release
            .item
            .title
            .clone()
    });
    assert_eq!(pick.release.item.title, best);
    // Back again with Shift+Tab, to the first group.
    for _ in 0..30 {
        p.cx.simulate_keystrokes("shift-tab");
    }
    p.cx.run_until_parked();
    assert!(p.drawn("find-group-0"));
}

#[gpui::test]
fn focus_stays_on_its_release_when_the_groups_change_order(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01", 1),
        release("x", "Example Manga v02 extra words here", 2),
    ]);
    let mut p = open(&feeds, None, None, cx);
    let groups = p.groups();
    assert_eq!(groups.len(), 2);
    // Focus on the second group's button.
    p.click("find-pick-1");
    p.events.borrow_mut().clear();
    let second = p.view.read_with(p.cx, |v, _| {
        v.results().found[groups[1].best()]
            .release
            .item
            .title
            .clone()
    });
    // Weak matches shown: the groups are worked out again.
    p.view.update(p.cx, |v, cx| v.set_weak(true, cx));
    p.cx.run_until_parked();
    p.press("enter");
    let events = p.events.borrow().clone();
    let [FindEvent::Pick(pick)] = events.as_slice() else {
        panic!("one pick: {events:?}");
    };
    assert_eq!(pick.release.item.title, second);
}

#[gpui::test]
fn at_360_px_the_buttons_go_under_the_text_inside_the_panel(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01-03", 1),
        release("x", "Example Manga v01-03 (Digital)", 2),
    ]);
    let p = open(&feeds, None, None, cx);
    p.cx.simulate_resize(size(px(360.0), px(640.0)));
    p.cx.run_until_parked();
    let panel = p.cx.debug_bounds("find-volumes").unwrap();
    assert!(panel.size.width < px(360.0));
    let group = p.cx.debug_bounds("find-group-0").unwrap();
    let pick = p.cx.debug_bounds("find-pick-0").unwrap();
    let expand = p.cx.debug_bounds("find-expand-0").unwrap();
    let title = p.cx.debug_bounds("find-group-title-0").unwrap();
    for (name, b) in [("group", group), ("pick", pick), ("expand", expand)] {
        assert!(
            b.origin.x >= panel.origin.x && b.right() <= panel.right(),
            "{name} inside the panel: {b:?} in {panel:?}"
        );
    }
    assert!(pick.origin.y >= title.bottom(), "under the text");
}

#[gpui::test]
fn at_2560_px_it_stays_its_width_in_the_middle(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Example Manga v01", 1)]);
    let p = open(&feeds, None, None, cx);
    p.cx.simulate_resize(size(px(2560.0), px(1440.0)));
    p.cx.run_until_parked();
    let panel = p.cx.debug_bounds("find-volumes").unwrap();
    assert_eq!(panel.size.width, px(PANEL_MAX));
    let mid = panel.origin.x + panel.size.width / 2.0;
    assert!((mid - px(1280.0)).abs() < px(1.0), "centred: {mid:?}");
    let group = p.cx.debug_bounds("find-group-0").unwrap();
    let pick = p.cx.debug_bounds("find-pick-0").unwrap();
    assert!(pick.right() <= panel.right());
    // Beside the text, on the group's line.
    assert!(pick.origin.y < group.bottom() && pick.bottom() > group.origin.y);
    // The panel is as tall as what it holds, not the window.
    assert!(panel.size.height < px(700.0), "{panel:?}");
}

#[gpui::test]
fn tab_goes_through_a_group_s_expand_button(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    many(&feeds, 2, 20);
    // A second feed with the same chapters: groups of two.
    let (_, b) = feeds.add("Feed B", PLAIN);
    b.put((1..=40).map(|n| release("x", &format!("Example Manga c{n:04} (Digital)"), 2)));
    let mut p = open(&feeds, None, None, cx);
    assert_eq!(p.groups()[1].items.len(), 2);
    p.click("find-pick-0");
    p.events.borrow_mut().clear();
    // From the first group's button, Tab reaches the next group's
    // expand button first.
    p.cx.simulate_keystrokes("tab");
    p.press("enter");
    assert!(p.drawn("find-item-1-0"), "the second group opened");
    assert!(p.events.borrow().is_empty());
}

#[gpui::test]
fn the_focused_row_stays_in_view_when_it_moves(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    many(&feeds, 1, 40);
    let mut p = open(&feeds, None, None, cx);
    p.click("find-pick-0");
    let first = p.groups()[0].best();
    // Its release now scores lowest: the group moves to the end.
    p.view.update(p.cx, |v, cx| {
        v.results.found[first].matched.score = 0.01;
        v.regroup();
        cx.notify();
    });
    p.cx.run_until_parked();
    let last = p.groups().len() - 1;
    assert_eq!(p.groups()[last].best(), first);
    assert!(p.drawn(&format!("find-group-{last}")), "scrolled to it");
}

#[gpui::test]
fn each_row_shows_its_release_name_and_language(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "[Group A] Example Manga v01 [EN]", 9),
        release("x", "Example Manga v01 (Digital) [Raw]", 3),
        release("x", "Example Manga v02\n(Digital)", 4),
    ]);
    let mut p = open(&feeds, None, None, cx);
    let groups = p.groups();
    assert_eq!(groups.len(), 2);
    // The group's line under what it covers is its best release's name.
    for gi in 0..2 {
        assert!(p.drawn(&format!("find-release-{gi}")), "release line {gi}");
    }
    let best = p.view.read_with(p.cx, |v, _| {
        release_text(&v.results().found[groups[0].best()]).to_string()
    });
    assert_eq!(best, "[Group A] Example Manga v01 [EN]");
    let second = p.view.read_with(p.cx, |v, _| {
        release_text(&v.results().found[groups[1].best()]).to_string()
    });
    assert_eq!(second, "Example Manga v02 (Digital)", "one line");
    // A language only where the name says one.
    assert!(p.drawn("find-lang-0"));
    assert!(!p.drawn("find-lang-1"));
    let text = p.cx.update(|_, cx| language_text(Language::English, cx));
    assert_eq!(text.as_ref(), "EN");

    // Every release of an open group shows its own name and language.
    p.click("find-expand-0");
    assert!(p.drawn("find-item-release-0-0"));
    assert!(p.drawn("find-item-release-0-1"));
    assert!(p.drawn("find-item-lang-0-0"));
    assert!(p.drawn("find-item-lang-0-1"));

    let before = p.frames();
    p.cx.executor().advance_clock(Duration::from_secs(30));
    p.cx.run_until_parked();
    assert_eq!(p.frames(), before, "idle");
}

#[gpui::test]
fn every_row_is_as_wide_as_the_list(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga v01", 1),
        release("x", "Example Manga v01 (Digital)", 2),
        release(
            "x",
            "Example Manga v02-10 (Digital) (Colour) [EN] [Group A]",
            3,
        ),
        release("x", "Example Manga c100", 4),
    ]);
    let mut p = open(&feeds, None, None, cx);
    p.click("find-expand-0");
    for width in [360.0, 1280.0, 2560.0] {
        p.cx.simulate_resize(size(px(width), px(1000.0)));
        p.cx.run_until_parked();
        let body = p.cx.debug_bounds("find-body").unwrap();
        let rows: Vec<_> = (0..5)
            .map(|ix| {
                p.cx.debug_bounds(leak(&format!("find-row-{ix}")))
                    .unwrap_or_else(|| panic!("row {ix} at {width}"))
            })
            .collect();
        let inner = body.size.width - px(SIDE * 2.0);
        for (ix, row) in rows.iter().enumerate() {
            assert!(
                (row.right() - rows[0].right()).abs() < px(0.5),
                "row {ix} ends with the others at {width}: {row:?} {:?}",
                rows[0]
            );
            if ix == 0 || ix > 2 {
                assert!(
                    (row.size.width - rows[0].size.width).abs() < px(0.5),
                    "group row {ix} as wide as the others at {width}"
                );
            }
            // As wide as the list, less a scrollbar at most.
            assert!(
                row.size.width + px(ITEM_INSET) + px(20.0) >= inner,
                "row {ix} fills the list at {width}: {row:?} in {body:?}"
            );
            assert!(row.right() <= body.right(), "inside at {width}");
        }
        // The buttons sit on the right edge, each row's at the same place.
        let picks: Vec<_> = [
            "find-pick-0",
            "find-pick-0-0",
            "find-pick-0-1",
            "find-pick-1",
            "find-pick-2",
        ]
        .iter()
        .map(|s| {
            p.cx.debug_bounds(s)
                .unwrap_or_else(|| panic!("{s} at {width}"))
        })
        .collect();
        for pick in &picks {
            assert!(
                (pick.right() - picks[0].right()).abs() < px(0.5),
                "picks aligned at {width}: {picks:?}"
            );
        }
    }
}

#[gpui::test]
fn ages_read_in_the_largest_whole_unit(cx: &mut TestAppContext) {
    globals(cx);
    let now = SystemTime::UNIX_EPOCH + Duration::from_hours(60 * 365 * 24);
    let ago = |days: u64| now - Duration::from_hours(days * 24);
    let cases: &[(SystemTime, &str, &str)] = &[
        (now + Duration::from_hours(1), "today", "hoy"),
        (now - Duration::from_hours(1), "today", "hoy"),
        (ago(1), "1 day ago", "hace 1 día"),
        (ago(3), "3 days ago", "hace 3 días"),
        (ago(29), "29 days ago", "hace 29 días"),
        (ago(30), "1 month ago", "hace 1 mes"),
        (ago(250), "8 months ago", "hace 8 meses"),
        (ago(364), "11 months ago", "hace 11 meses"),
        (ago(365), "1 year ago", "hace 1 año"),
        (ago(3719), "10 years ago", "hace 10 años"),
    ];
    for (language, pick) in [("en", 1), ("es", 2)] {
        cx.update(|cx| cx.set_global(I18n::new(language)));
        for case in cases {
            let want = if pick == 1 { case.1 } else { case.2 };
            let got = cx.update(|cx| age(case.0, now, cx));
            assert_eq!(got.as_ref(), want, "{language}");
        }
    }
}

#[gpui::test]
fn seeders_and_leechers_are_said_in_words(cx: &mut TestAppContext) {
    globals(cx);
    for (language, s1, l0) in [
        ("en", "1 seeder", "0 leechers"),
        ("es", "1 semilla", "0 descargando"),
    ] {
        cx.update(|cx| cx.set_global(I18n::new(language)));
        let (a, b) = cx.update(|cx| {
            let mut a = FluentArgs::new();
            a.set("count", 1);
            let mut b = FluentArgs::new();
            b.set("count", 0);
            (
                cx.t_args("find-seeders", &a).to_string(),
                cx.t_args("find-leechers", &b).to_string(),
            )
        });
        assert_eq!((a.as_str(), b.as_str()), (s1, l0));
    }
}
