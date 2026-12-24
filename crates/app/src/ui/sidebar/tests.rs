// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, Entity, KeyUpEvent, Keystroke, Modifiers, Pixels, TestAppContext,
    VisualTestContext, px, size,
};

use crate::{
    i18n::I18n,
    images::ImageCache,
    nav::Route,
    prefs::Prefs,
    services::Services,
    settings::SettingsStore,
    theme::Theme,
    ui::{layout::ContentBox, root::AppRoot},
};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
}

fn root(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
) -> (Entity<AppRoot>, &mut VisualTestContext) {
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let services = cx.new(|_| Services::detached());
    let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, services, window, cx));
    cx.simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
    (root, cx)
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
}

/// Enter down and up: a focused control clicks on the release.
fn press_enter(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

fn width(cx: &mut VisualTestContext) -> Pixels {
    bounds(cx, "sidebar").size.width
}

/// The saved choice, once the sidebar has saved it.
fn collapsed_setting(cx: &mut VisualTestContext) -> bool {
    cx.executor().advance_clock(super::SAVE_AFTER);
    cx.run_until_parked();
    cx.update(|_, cx| Prefs::settings(cx).sidebar.collapsed)
}

#[gpui::test]
fn the_button_folds_to_the_rail_and_ctrl_b_opens_it_again(cx: &mut TestAppContext) {
    init(cx);
    let (_root, cx) = root(cx, 1280.0, 800.0);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    assert!(
        (width(cx) - px(232.0)).abs() < px(0.5),
        "expanded by default"
    );
    assert!(!collapsed_setting(cx));

    // Beside the brand, at the top right, inside the sidebar.
    let sidebar = bounds(cx, "sidebar");
    let toggle = bounds(cx, "sidebar-toggle");
    assert!((toggle.size.width - px(32.0)).abs() < px(0.5), "{toggle:?}");
    assert!(toggle.right() <= sidebar.right() - px(14.0) + px(0.5));
    assert!(toggle.left() > sidebar.center().x, "at the right");
    assert!(
        toggle.bottom() < bounds(cx, "nav-search").top(),
        "above Search"
    );

    click(cx, "sidebar-toggle");
    assert!((width(cx) - px(68.0)).abs() < px(0.5), "the rail");
    assert!(collapsed_setting(cx), "the choice is kept");
    let sidebar = bounds(cx, "sidebar");
    let toggle = bounds(cx, "sidebar-toggle");
    assert!(
        toggle.left() >= sidebar.left() && toggle.right() <= sidebar.right(),
        "in the rail: {toggle:?}"
    );
    assert!(
        toggle.bottom() <= bounds(cx, "nav-search").top(),
        "under the logo"
    );
    assert!(cx.debug_bounds("activity-mark").is_some());
    assert!(cx.debug_bounds("activity-chip").is_none());
    for entry in ["nav-search", "nav-home", "nav-settings", "activity-mark"] {
        let b = bounds(cx, entry);
        assert!(
            b.left() >= sidebar.left() && b.right() <= sidebar.right(),
            "{entry} fits the rail: {b:?}"
        );
    }

    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!((width(cx) - px(232.0)).abs() < px(0.5));
    assert!(!collapsed_setting(cx));
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!((width(cx) - px(68.0)).abs() < px(0.5));
}

#[gpui::test]
fn a_saved_fold_is_where_the_next_start_begins(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| Prefs::record(cx, |s| s.sidebar.collapsed = true));
    let (root, cx) = root(cx, 1280.0, 800.0);
    assert!((width(cx) - px(68.0)).abs() < px(0.5));
    assert!(root.read_with(cx, |r, cx| r.sidebar().read(cx).is_collapsed()));
}

#[gpui::test]
fn the_width_slides_and_nothing_wraps_on_the_way(cx: &mut TestAppContext) {
    init(cx);
    let (_root, cx) = root(cx, 1280.0, 800.0);
    let home_full = bounds(cx, "nav-home").size;
    let search_full = bounds(cx, "nav-search").size.width;
    click(cx, "sidebar-toggle");
    let w = width(cx);
    assert!(w > px(68.5), "it starts where it was and slides: {w:?}");
    // The rail is drawn at once: the edge closes over it, no label wraps.
    assert!(cx.debug_bounds("activity-mark").is_some());
    let home = bounds(cx, "nav-home");
    assert!((home.size.width - px(44.0)).abs() < px(0.5), "{home:?}");
    assert_eq!(home.size.height, home_full.height);

    // Settle in the rail, then unfold from it.
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_keystrokes("ctrl-b ctrl-b");
    cx.run_until_parked();
    assert!((width(cx) - px(68.0)).abs() < px(0.5));
    // GPUI times the slides on the executor's clock: let the last one end
    // before motion comes back, or it would play from its start.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    let w = width(cx);
    assert!(w < px(231.5), "it opens from the rail: {w:?}");
    // The full sidebar is laid out at its final width and the edge clips
    // it: the entries are already wider than what shows of them.
    let home = bounds(cx, "nav-home");
    let search = bounds(cx, "nav-search");
    assert_eq!(home.size, home_full, "labels keep one line, at full width");
    assert_eq!(search.size.width, search_full);
    assert!(
        (search_full - (px(232.0 - 28.0 - 1.0))).abs() < px(0.5),
        "{search_full:?}"
    );
    assert!(home.size.width > w - px(28.0), "wider than the edge shows");
    assert!(cx.debug_bounds("activity-chip").is_some());
}

#[gpui::test]
fn a_fold_during_a_slide_starts_where_the_edge_is(cx: &mut TestAppContext) {
    init(cx);
    let (_root, cx) = root(cx, 1280.0, 800.0);
    let length = cx.update(|_, cx| Theme::get(cx).motion.fast);
    let half = length / 2;
    let eased = crate::theme::ease_out(0.5);
    let near = |a: Pixels, b: f32| (a - px(b)).abs() < px(0.5);
    // Time passes on the executor's clock; the next frame draws it.
    let wait = |cx: &mut VisualTestContext, d: Duration| {
        cx.executor().advance_clock(d);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };

    // Halfway through the fold, on the executor's clock as GPUI times it.
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(near(width(cx), 232.0), "it starts where it was");
    wait(cx, half);
    let mid = 232.0 + (68.0 - 232.0) * eased;
    assert!(near(width(cx), mid), "{:?}, eased {mid}", width(cx));

    // Changed its mind: it opens again from there, not from the rail.
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(near(width(cx), mid), "no jump: {:?}", width(cx));
    wait(cx, half);
    let back = mid + (232.0 - mid) * eased;
    assert!(near(width(cx), back), "{:?}, eased {back}", width(cx));
    wait(cx, length);
    assert!(near(width(cx), 232.0));
    assert!(!collapsed_setting(cx));
}

#[gpui::test]
fn a_fold_not_yet_saved_is_saved_when_the_window_closes(cx: &mut TestAppContext) {
    init(cx);
    let (root, vcx) = root(cx, 1280.0, 800.0);
    vcx.simulate_keystrokes("ctrl-b");
    drop(root);
    vcx.update(|window, _| window.remove_window());
    vcx.run_until_parked();
    // Before the save was due.
    assert!(cx.update(|cx| Prefs::settings(cx).sidebar.collapsed));
}

#[gpui::test]
fn a_fold_not_yet_saved_is_saved_when_the_app_quits(cx: &mut TestAppContext) {
    init(cx);
    let (_root, vcx) = root(cx, 1280.0, 800.0);
    vcx.simulate_keystrokes("ctrl-b");
    cx.update(gpui::App::shutdown);
    assert!(cx.update(|cx| Prefs::settings(cx).sidebar.collapsed));
}

#[gpui::test]
fn ctrl_b_over_the_palette_or_a_dialog_does_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (root, cx) = root(cx, 1280.0, 800.0);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_input("ab");
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    let palette = root
        .read_with(cx, |r, _| r.palette().cloned())
        .expect("the palette is open");
    assert_eq!(
        palette.read_with(cx, crate::ui::palette::Palette::query),
        "ab",
        "the query keeps what was typed"
    );
    assert!(
        !collapsed_setting(cx),
        "the sidebar stays behind the palette"
    );
    assert!((width(cx) - px(232.0)).abs() < px(0.5));

    cx.simulate_keystrokes("escape");
    root.update_in(cx, |r, window, cx| {
        r.open_list_dialog(
            crate::ui::lists::OpenListDialog::Create(tracker::MediaKind::Anime),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    let dialog = root
        .read_with(cx, |r, _| r.dialog().cloned())
        .expect("the dialog is open");
    cx.simulate_input("ab");
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    let field = dialog
        .read_with(cx, |d, _| d.field().cloned())
        .expect("a name field");
    assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "ab");
    assert!(
        !collapsed_setting(cx),
        "the sidebar stays behind the dialog"
    );
}

#[gpui::test]
fn ctrl_b_in_a_field_on_a_screen_folds_and_types_nothing(cx: &mut TestAppContext) {
    init(cx);
    let (root, cx) = root(cx, 1280.0, 800.0);
    let settings = root.read_with(cx, |r, _| r.settings_view().clone());
    settings.update(cx, |s, cx| {
        s.show(crate::ui::settings::Section::Library, cx);
    });
    root.update(cx, |r, cx| r.navigate(Route::Settings, cx));
    cx.run_until_parked();
    let field = settings.read_with(cx, |s, cx| s.folders().read(cx).field().clone());
    cx.update(|window, cx| {
        let handle = gpui::Focusable::focus_handle(field.read(cx), cx);
        window.focus(&handle, cx);
    });
    cx.simulate_input("ab");
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert_eq!(field.read_with(cx, |f, _| f.text().to_owned()), "ab");
    assert!(
        collapsed_setting(cx),
        "the screen's field lets the key through"
    );
}

#[gpui::test]
fn every_entry_is_a_tab_stop_and_opens_with_the_keyboard(cx: &mut TestAppContext) {
    init(cx);
    for collapsed in [false, true] {
        let (root, cx) = root(cx, 1280.0, 800.0);
        if collapsed != root.read_with(cx, |r, cx| r.sidebar().read(cx).is_collapsed()) {
            cx.simulate_keystrokes("ctrl-b");
            cx.run_until_parked();
        }
        let activity = root.read_with(cx, |r, _| r.activity().clone());
        let chip = activity.read_with(cx, |a, _| a.focus_handle().clone());
        let focused = |cx: &mut VisualTestContext| cx.update(|window, cx| window.focused(cx));
        // The toggle, Search, six entries, then the activity mark.
        let mut seen = Vec::new();
        for _ in 0..8 {
            cx.simulate_keystrokes("tab");
            let id = focused(cx).expect("something has focus");
            assert!(!seen.contains(&id), "{collapsed}: a new stop each time");
            assert!(!cx.update(|window, _| chip.is_focused(window)));
            seen.push(id);
        }
        cx.simulate_keystrokes("tab");
        assert!(
            cx.update(|window, _| chip.is_focused(window)),
            "{collapsed}: the ninth stop is the activity"
        );
        // Back to Library (toggle, Search, Home, Library) and Enter.
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab shift-tab");
        press_enter(cx);
        assert_eq!(
            root.read_with(cx, |r, _| r.history().current()),
            Route::Library,
            "{collapsed}"
        );
    }
}

#[gpui::test]
fn the_toggle_keeps_focus_when_it_moves(cx: &mut TestAppContext) {
    init(cx);
    let (root, cx) = root(cx, 1280.0, 800.0);
    cx.simulate_keystrokes("tab");
    let before = cx.update(|window, cx| window.focused(cx));
    press_enter(cx);
    assert!(root.read_with(cx, |r, cx| r.sidebar().read(cx).is_collapsed()));
    assert_eq!(
        cx.update(|window, cx| window.focused(cx)),
        before,
        "focus is on the button under the logo"
    );
}

#[gpui::test]
fn a_narrow_window_keeps_the_rail_whatever_the_choice(cx: &mut TestAppContext) {
    init(cx);
    let (root, cx) = root(cx, 760.0, 700.0);
    assert!((width(cx) - px(68.0)).abs() < px(0.5));
    assert!(
        cx.debug_bounds("sidebar-toggle").is_none(),
        "nothing to unfold to"
    );
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(!root.read_with(cx, |r, cx| r.sidebar().read(cx).is_collapsed()));
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    cx.run_until_parked();
    assert!((width(cx) - px(232.0)).abs() < px(0.5), "the choice wins");
}

/// The screen takes the rest of the window and its content box stays
/// centred in it, the sidebar folded or not.
#[gpui::test]
fn the_screen_grows_into_the_room_and_stays_centred(cx: &mut TestAppContext) {
    init(cx);
    for (w, h) in [(2560.0, 1440.0), (880.0, 600.0)] {
        for collapsed in [false, true] {
            let (root, cx) = root(cx, w, h);
            cx.update(|_, cx| cx.set_reduce_motion(true));
            root.update(cx, |r, cx| r.navigate(Route::Library, cx));
            if collapsed != root.read_with(cx, |r, cx| r.sidebar().read(cx).is_collapsed()) {
                cx.simulate_keystrokes("ctrl-b");
            }
            cx.run_until_parked();
            let sidebar = bounds(cx, "sidebar");
            let expected = if collapsed { 68.0 } else { 232.0 };
            assert!((sidebar.size.width - px(expected)).abs() < px(0.5));
            let screen = bounds(cx, "screen");
            assert!((screen.left() - sidebar.right()).abs() < px(0.5));
            assert!((screen.right() - px(w)).abs() < px(0.5), "{w}: {screen:?}");
            let theme = cx.update(|_, cx| Theme::get(cx).clone());
            let cb = ContentBox::new(screen.size.width, px(w), &theme);
            let margin = (screen.size.width - cb.width) / 2.0;
            let left = bounds(cx, "list-current").left();
            assert!(
                (left - (screen.left() + margin)).abs() < px(1.0),
                "{w} {collapsed}: the content starts {left:?}, centred is {margin:?} in"
            );
            assert!(
                screen.left() + margin + cb.width <= px(w) + px(0.5),
                "no overflow"
            );
            if w > 2000.0 {
                assert_eq!(cb.width, theme.layout.page_max, "capped, not stretched");
            }
        }
    }
}

/// Folding redraws the sidebar; the cached screen draws again because
/// its room changed. A hover on the toggle redraws the sidebar only.
#[gpui::test]
fn folding_redraws_what_changed(cx: &mut TestAppContext) {
    init(cx);
    let (root, cx) = root(cx, 1280.0, 800.0);
    root.update(cx, |r, cx| r.navigate(Route::Library, cx));
    cx.run_until_parked();
    let sidebar = root.read_with(cx, |r, _| r.sidebar().clone());
    let library = root.read_with(cx, |r, _| r.library_view().clone());
    let renders = |cx: &mut VisualTestContext| {
        (
            sidebar.read_with(cx, |s, _| s.renders),
            library.read_with(cx, |l, _| l.renders),
        )
    };
    let before = renders(cx);
    let at = bounds(cx, "sidebar-toggle").center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.run_until_parked();
    let hovered = renders(cx);
    assert!(hovered.0 > before.0, "the icon brightens");
    assert_eq!(hovered.1, before.1, "the screen keeps its frame");

    let before_left = bounds(cx, "list-current").left();
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    let after = renders(cx);
    assert!(after.0 > hovered.0, "the sidebar drew the rail");
    assert!(after.1 > hovered.1, "the screen drew its wider room");
    assert!(bounds(cx, "list-current").left() < before_left);
}

#[gpui::test]
fn downloads_has_an_entry_with_a_badge_for_those_on_their_way(cx: &mut TestAppContext) {
    use crate::services::{activity::Download, worker::Event};
    init(cx);
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let services = cx.new(|_| Services::detached());
    let given = services.clone();
    let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, given, window, cx));
    cx.simulate_resize(size(px(1280.0), px(800.0)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("nav-downloads").is_some(), "always there");
    assert!(cx.debug_bounds("nav-downloads-badge").is_none());
    let download = |id: u64, paused: bool| Download {
        id,
        name: format!("Example Manga v0{id}"),
        progress: 0.5,
        rate: 1_000_000,
        peers: 4,
        paused,
        eta: None,
        remote: None,
        work: None,
    };
    let list = vec![download(1, false), download(2, false), download(3, true)];
    services.update(cx, |s, cx| s.apply(Event::Downloads(list), cx));
    cx.run_until_parked();
    let sidebar = root.read_with(cx, |r, _| r.sidebar().clone());
    assert_eq!(
        sidebar.read_with(cx, |s, _| s.active_downloads()),
        2,
        "paused ones are not counted"
    );
    let badge = bounds(cx, "nav-downloads-badge");
    assert!(bounds(cx, "nav-downloads").contains(&badge.center()));
    click(cx, "nav-downloads");
    assert_eq!(
        root.read_with(cx, |r, _| r.history().current()),
        Route::Downloads
    );
    assert!(
        cx.debug_bounds("downloads").is_some(),
        "the screen is drawn"
    );
    let view = root.read_with(cx, |r, _| r.downloads_view().clone());
    assert!(
        view.read_with(cx, |v, _| v.items().is_empty()),
        "no download service, no rows"
    );
    assert!(cx.debug_bounds("downloads-empty").is_some());
    // Folded, the rail keeps the entry and drops the count.
    cx.simulate_keystrokes("ctrl-b");
    cx.run_until_parked();
    assert!(cx.debug_bounds("nav-downloads-badge").is_none());
}

/// The role, label and selected state of each node of the last
/// accessibility tree whose element is `id`.
fn a11y(cx: &mut VisualTestContext, id: &str) -> Vec<(String, Option<String>, Option<bool>)> {
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("a tree was built");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let element = format!("Name({id:?})");
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|n| n["element_id"].as_str() == Some(element.as_str()))
        .map(|n| {
            (
                n["aria"]["role"].as_str().unwrap_or_default().to_owned(),
                n["aria"]["label"].as_str().map(str::to_owned),
                n["aria"]["selected"].as_bool(),
            )
        })
        .collect()
}

#[gpui::test]
fn the_sidebar_is_named_for_a_screen_reader(cx: &mut TestAppContext) {
    use crate::i18n::Translate as _;
    init(cx);
    let (_root, cx) = root(cx, 1280.0, 800.0);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let (toggle, search, home, library) = cx.update(|_, cx| {
        (
            cx.t("sidebar-collapse"),
            cx.t("nav-search"),
            cx.t("nav-home"),
            cx.t("nav-library"),
        )
    });
    let toggle_node = a11y(cx, "sidebar-toggle");
    assert_eq!(toggle_node.len(), 1);
    let expanded = cx.update(|window, _| {
        let json = window.debug_a11y_tree_json().unwrap();
        let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
        tree["nodes"]
            .as_object()
            .unwrap()
            .values()
            .find(|n| n["element_id"].as_str() == Some("Name(\"sidebar-toggle\")"))
            .and_then(|n| n["aria"]["expanded"].as_bool())
    });
    assert_eq!(expanded, Some(true), "the sidebar is open");
    assert_eq!(
        (toggle_node[0].0.as_str(), toggle_node[0].1.as_deref()),
        ("Button", Some(toggle.as_ref()))
    );
    let search_node = a11y(cx, "nav-search");
    assert_eq!(
        (search_node[0].0.as_str(), search_node[0].1.as_deref()),
        ("Button", Some(search.as_ref()))
    );
    assert_eq!(
        a11y(cx, "nav-home"),
        [("Link".to_owned(), Some(home.to_string()), Some(true))],
        "the screen shown"
    );
    assert_eq!(
        a11y(cx, "nav-library"),
        [("Link".to_owned(), Some(library.to_string()), Some(false))]
    );
}

#[gpui::test]
fn the_brand_shows_the_logo_in_the_sidebar_and_in_the_rail(cx: &mut TestAppContext) {
    init(cx);
    let (_root, cx) = root(cx, 1280.0, 800.0);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    for rail in [false, true] {
        let sidebar = bounds(cx, "sidebar");
        let logo = bounds(cx, "brand-logo");
        assert!(
            (logo.size.width - px(26.0)).abs() < px(0.5)
                && (logo.size.height - px(26.0)).abs() < px(0.5),
            "rail {rail}: {logo:?}"
        );
        assert!(
            logo.left() >= sidebar.left() && logo.right() <= sidebar.right(),
            "rail {rail}: inside the sidebar"
        );
        assert!(
            logo.bottom() <= bounds(cx, "sidebar-toggle").top() + px(0.5) || !rail,
            "in the rail the fold button sits under the logo"
        );
        if !rail {
            click(cx, "sidebar-toggle");
        }
    }
}
