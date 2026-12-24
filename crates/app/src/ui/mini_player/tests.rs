// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The mini player's mode and its box, alone and in the app's root.
//! Fictional names only.

use std::sync::Arc;

use gpui::{
    AppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, px, size,
};
use player::{Call, Control, FakePlayer, Player as _, Snapshot};

use super::{MIN_WIDTH, MiniPlayer, Mode, Placement, STRIP_BELOW, WIDTH, placement};
use crate::in_window::TestSurface;
use crate::{
    i18n::I18n,
    images::ImageCache,
    nav::Route,
    prefs::Prefs,
    services::{
        PlayerState, Services,
        playback::{Episode, NowPlaying, Playback, StoreSink},
        worker::Event,
    },
    settings::SettingsStore,
    theme::Theme,
    ui::root::AppRoot,
};

#[test]
fn the_mode_follows_the_button_navigation_and_the_end() {
    let mut mini = MiniPlayer::default();
    assert_eq!(mini.mode(), Mode::Full, "a video starts full");
    mini.toggle();
    assert_eq!(mini.mode(), Mode::Mini);
    mini.toggle();
    assert_eq!(mini.mode(), Mode::Full);
    mini.navigated();
    assert_eq!(mini.mode(), Mode::Mini, "another page: the box");
    mini.navigated();
    assert_eq!(mini.mode(), Mode::Mini, "and another: still the box");
    mini.expand();
    assert_eq!(mini.mode(), Mode::Full);
    mini.navigated();
    mini.ended();
    assert_eq!(mini.mode(), Mode::Full, "the next video starts full");
}

#[test]
fn the_box_keeps_its_size_while_the_column_has_room() {
    for column in [600.0, 1000.0, 2300.0] {
        let at = placement(column, column + 260.0, 1000.0);
        assert_eq!(
            at,
            Placement {
                strip: false,
                width: WIDTH,
                height: 202.0,
                margin: super::MARGIN,
            },
            "{column}"
        );
    }
}

#[test]
fn a_narrow_column_shrinks_the_box_down_to_its_least() {
    let at = placement(320.0, 620.0, 1000.0);
    assert_eq!((at.strip, at.width, at.height), (false, 288.0, 162.0));
    let at = placement(250.0, 620.0, 1000.0);
    assert_eq!(at.width, MIN_WIDTH.min(250.0 - 2.0 * super::MARGIN));
    // Never wider than the column less its margins.
    assert!(at.width + 2.0 * at.margin <= 250.0);
    let at = placement(400.0, 700.0, 1000.0);
    assert_eq!(at.width, WIDTH.min(400.0 - 32.0));
    assert!(at.width >= MIN_WIDTH);
}

#[test]
fn a_short_window_keeps_room_for_the_page() {
    // 40 % of 400 px is 160: the box is 160 tall at most, never under
    // its least width.
    let at = placement(1000.0, 1280.0, 400.0);
    assert_eq!((at.width, at.height), (284.0, 159.0));
    let at = placement(1000.0, 1280.0, 200.0);
    assert_eq!(at.width, MIN_WIDTH);
}

#[test]
fn under_the_strip_width_it_is_a_strip_as_wide_as_the_column() {
    let at = placement(360.0, 360.0, 800.0);
    assert_eq!(
        at,
        Placement {
            strip: true,
            width: 360.0,
            height: 202.0,
            margin: 0.0,
        }
    );
    assert!(placement(STRIP_BELOW - 1.0, STRIP_BELOW - 1.0, 800.0).strip);
    assert!(!placement(STRIP_BELOW - 60.0, STRIP_BELOW, 800.0).strip);
    // Short: the strip is capped and the video fitted in it.
    assert_eq!(placement(500.0, 500.0, 400.0).height, 160.0);
}

// --- In the root ---------------------------------------------------

struct Shell {
    services: Entity<Services>,
    player: Arc<FakePlayer>,
    surface: video::VideoSurface,
    _sink: Option<Box<dyn player::FrameSink>>,
    dir: tempfile::TempDir,
}

/// The shell at `width` × 800, playing on a scripted player, with a live
/// video subsurface (`helper`) or none.
fn shell(width: f32, helper: bool, cx: &mut TestAppContext) -> (Shell, &mut VisualTestContext) {
    let surface = video::VideoSurface::without_wayland();
    let sink = helper.then(|| surface.sink());
    let test_surface = surface.clone();
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
        cx.set_global(TestSurface(test_surface));
    });
    let dir = tempfile::tempdir().unwrap();
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let player = Arc::new(FakePlayer::new());
    let playback = Arc::new(Playback::new(
        player.clone(),
        store.clone(),
        Arc::new(StoreSink(store)),
        Arc::new(|| domain::time::Timestamp::from_millis(1_800_000_000_000)),
    ));
    let services = cx.new(|_| Services::detached());
    services.update(cx, |s, cx| {
        s.apply(
            Event::Player(PlayerState::Ready {
                version: player::process::MIN_VERSION,
                path: std::path::PathBuf::from("/opt/player/bin/mpv"),
                playback,
            }),
            cx,
        );
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let held = services.clone();
    let (_root, vcx) = cx.add_window_view(|window, cx| AppRoot::new(images, held, window, cx));
    vcx.simulate_resize(size(px(width), px(800.0)));
    vcx.run_until_parked();
    let shell = Shell {
        services,
        player,
        surface,
        _sink: sink,
        dir,
    };
    (shell, vcx)
}

/// A file loaded and playing, or nothing (`loaded` false).
fn report(shell: &Shell, loaded: bool, cx: &mut VisualTestContext) {
    let mut snapshot = Snapshot::default();
    if loaded {
        let path = shell.dir.path().join("Example Anime - 04.mkv");
        std::fs::write(&path, b"").unwrap();
        let media = player::Media::new(
            player::Location::file(&path).unwrap(),
            domain::media::Container::Matroska,
            "Example Anime – 4",
        )
        .unwrap();
        snapshot.load = Some(shell.player.open(media).unwrap());
        snapshot.title = Some("Example Anime – 4".into());
        snapshot.loaded = true;
        snapshot.running = true;
    }
    let now = Event::NowPlaying(Arc::new(NowPlaying {
        episode: loaded.then(|| Episode::Chapter(domain::ids::ChapterId::from_raw(4))),
        next: None,
        next_number: None,
        resumed: false,
        cached: false,
        auto_next: true,
        keeps: crate::settings::PlayKeeps::Cache,
        snapshot,
        loading: None,
        stream: None,
        release: None,
    }));
    shell.services.update(cx, |s, cx| s.apply(now, cx));
    draw(cx);
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_click(at, Modifiers::none());
    draw(cx);
}

fn mini_shown(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("mini-player").is_some()
}

fn root(cx: &mut VisualTestContext) -> Entity<AppRoot> {
    cx.update(|window, _| window.root::<AppRoot>().flatten().unwrap())
}

#[gpui::test]
fn the_bars_button_shrinks_the_video_and_brings_it_back(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    assert!(!mini_shown(cx), "a video starts in the whole column");
    let placed = shell.surface.stats().placed;
    let page = bounds(cx, "screen-area");
    click(cx, "now-playing-small");
    assert!(mini_shown(cx));
    let stats = shell.surface.stats();
    assert!(stats.placed > placed, "the subsurface goes to the box");
    assert_eq!(stats.restacked, 1, "above GPUI's surface");
    // The bar stays, under the box, and the page keeps all its room down
    // to the bar: the box floats over it. (In the full view the bar
    // floats over the video instead, so the area reached the window's
    // foot there.)
    let (video, bar) = (bounds(cx, "mini-player"), bounds(cx, "now-playing"));
    assert!(video.bottom() <= bar.top(), "{video:?} {bar:?}");
    let area = bounds(cx, "screen-area");
    assert_eq!(
        (area.origin, area.size.width),
        (page.origin, page.size.width),
        "the page is not narrowed or moved"
    );
    assert!(
        (area.bottom() - bar.top()).abs() < px(0.5),
        "the page reaches the bar: {area:?} {bar:?}"
    );
    let controls = bounds(cx, "mini-player-controls");
    assert!(
        controls.top() >= video.bottom(),
        "the buttons are under the video"
    );
    click(cx, "now-playing-small");
    assert!(!mini_shown(cx));
    assert_eq!(shell.surface.stats().restacked, 2, "below it again");
    // The helper never heard of a small window.
    let calls = shell.player.calls();
    assert!(
        !calls.contains(&Call::Control(Control::SmallWindow(true))),
        "{calls:?}"
    );
}

#[gpui::test]
fn another_page_shrinks_the_video_and_the_box_brings_it_back(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    let root = root(cx);
    root.update(cx, |r, cx| r.navigate(Route::Library, cx));
    draw(cx);
    assert!(mini_shown(cx), "the page shows, the video in the box");
    root.update(cx, |r, cx| r.navigate(Route::Settings, cx));
    draw(cx);
    assert!(mini_shown(cx), "still in the box on the next page");
    click(cx, "mini-player");
    assert!(!mini_shown(cx), "the box: back to the full view");
    // Back, to the page before: the box again.
    root.update(cx, AppRoot::back);
    draw(cx);
    assert!(mini_shown(cx));
    click(cx, "mini-player-expand");
    assert!(!mini_shown(cx), "Expand: back to the full view");
}

#[gpui::test]
fn the_boxs_buttons_reach_the_player(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    click(cx, "now-playing-small");
    click(cx, "mini-player-play");
    assert!(mini_shown(cx), "Play or pause stays in the box");
    click(cx, "mini-player-close");
    let calls = shell.player.calls();
    assert!(
        calls.contains(&Call::Control(Control::TogglePause)),
        "{calls:?}"
    );
    assert!(calls.contains(&Call::Stop), "{calls:?}");
    // Stopped: the next video fills the column again.
    report(&shell, false, cx);
    assert!(!mini_shown(cx));
    report(&shell, true, cx);
    assert!(!mini_shown(cx), "the next video starts full");
}

#[gpui::test]
fn without_a_helper_there_is_no_mini_player(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, false, cx);
    report(&shell, true, cx);
    let root = root(cx);
    root.update(cx, |r, cx| r.navigate(Route::Library, cx));
    draw(cx);
    assert!(!mini_shown(cx));
    // The button is mpv's small window, as before.
    click(cx, "now-playing-small");
    assert!(!mini_shown(cx));
    let calls = shell.player.calls();
    assert!(
        calls.contains(&Call::Control(Control::SmallWindow(true))),
        "{calls:?}"
    );
}

/// The box sits at the bottom right of the content column, over the
/// bar, and keeps its corner and size as the window changes; narrow, it
/// is a strip as wide as the column.
#[gpui::test]
fn the_box_keeps_its_corner_as_the_window_resizes(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    click(cx, "now-playing-small");
    let check = |cx: &mut VisualTestContext, width: f32| {
        cx.simulate_resize(size(px(width), px(800.0)));
        draw(cx);
        let (video, screen, bar) = (
            bounds(cx, "mini-player"),
            bounds(cx, "screen"),
            bounds(cx, "now-playing"),
        );
        let near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.0);
        let under = px(super::CONTROLS);
        if width < STRIP_BELOW {
            assert!(near(video.left(), screen.left()), "{width}: {video:?}");
            assert!(near(video.right(), screen.right()), "{width}: {video:?}");
            assert!(
                near(video.bottom() + under, bar.top()),
                "{width}: {video:?}"
            );
        } else {
            assert!(near(video.size.width, px(WIDTH)), "{width}: {video:?}");
            assert!(near(video.size.height, px(202.0)), "{width}: {video:?}");
            assert!(
                near(screen.right() - video.right(), px(super::MARGIN)),
                "{width}: {video:?} {screen:?}"
            );
            assert!(
                near(bar.top() - video.bottom(), px(super::MARGIN) + under),
                "{width}: {video:?} {bar:?}"
            );
        }
    };
    for width in [1280.0, 2560.0, 900.0, 480.0, 360.0, 1280.0] {
        check(cx, width);
    }
}

/// In the box the video's keys still drive the player and the bar never
/// hides; fullscreen, from the box, expands the video first, and the box
/// again leaves the fullscreen the video asked for.
#[gpui::test]
fn in_the_box_the_keys_work_and_fullscreen_expands(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    click(cx, "now-playing-small");
    assert!(mini_shown(cx));
    let full = |cx: &mut VisualTestContext| cx.update(|window, _| window.is_fullscreen());
    cx.simulate_keystrokes("space m");
    draw(cx);
    let controls: Vec<_> = shell
        .player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Control(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(
        controls,
        vec![Control::TogglePause, Control::Mute(true)],
        "the keys reach the player from the box"
    );
    cx.executor()
        .advance_clock(crate::ui::video_controls::HIDE_AFTER * 3);
    draw(cx);
    assert!(
        !root(cx).read_with(cx, |r, _| r.video_bar_hidden()),
        "the bar never hides under the box"
    );
    // The bar's order: audio, subtitles, volume, Stop, mini, fullscreen.
    let order = [
        "now-playing-mute",
        "now-playing-stop",
        "now-playing-small",
        "now-playing-fullscreen",
    ];
    let xs: Vec<_> = order.iter().map(|s| bounds(cx, s).left()).collect();
    assert!(xs.is_sorted(), "{order:?}: {xs:?}");
    cx.simulate_keystrokes("f");
    draw(cx);
    assert!(!mini_shown(cx), "expanded");
    assert!(full(cx), "and fullscreen");
    click(cx, "now-playing-small");
    assert!(mini_shown(cx));
    assert!(!full(cx), "the box leaves the video's fullscreen");
    click(cx, "now-playing-fullscreen");
    assert!(!mini_shown(cx) && full(cx), "the bar's button too");
}

/// Where the subsurface is now: shown in the box, above, or hidden.
fn shown_above(shell: &Shell) -> bool {
    shell
        .surface
        .geometry()
        .is_some_and(|(rect, stack)| !rect.is_empty() && stack == video::Stack::Above)
}

/// While the palette is open, the video goes from the box, so the
/// palette draws over the black card; closed, the video is back.
#[gpui::test]
fn the_palette_hides_the_video_in_the_box(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report(&shell, true, cx);
    click(cx, "now-playing-small");
    assert!(shown_above(&shell), "{:?}", shell.surface.geometry());
    cx.simulate_keystrokes("ctrl-k");
    draw(cx);
    assert!(cx.debug_bounds("palette-backdrop").is_some());
    assert!(mini_shown(cx), "the box stays, black");
    let hidden = shell.surface.geometry().map(|(rect, _)| rect);
    assert_eq!(hidden, Some(video::Rect::default()), "hidden");
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("palette-backdrop").is_none());
    draw(cx);
    assert!(shown_above(&shell), "back: {:?}", shell.surface.geometry());
}

/// The bar's track menu, opened over the box, hides the video; a menu
/// that misses the box would not.
#[gpui::test]
fn the_bars_menu_over_the_box_hides_the_video(cx: &mut TestAppContext) {
    let (shell, cx) = shell(1280.0, true, cx);
    report_with_tracks(&shell, cx);
    click(cx, "now-playing-small");
    assert!(shown_above(&shell));
    click(cx, "now-playing-audio");
    let menu = bounds(cx, "now-playing-audio-menu");
    let video = bounds(cx, "mini-player");
    let common = menu.intersect(&video);
    let meets = common.size.width > px(0.0) && common.size.height > px(0.0);
    draw(cx);
    assert_eq!(!shown_above(&shell), meets, "menu {menu:?}, box {video:?}");
    assert!(meets, "the test wants a menu that reaches the box");
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("now-playing-audio-menu").is_none());
    assert!(
        shown_above(&shell),
        "closed: {:?}",
        shell.surface.geometry()
    );
}

#[gpui::test]
fn nothing_over_the_box_covers_nothing(cx: &mut TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        super::new_frame(cx);
        let rect = Bounds::new(gpui::point(px(10.0), px(10.0)), size(px(100.0), px(50.0)));
        assert_eq!(super::covered(rect, window, cx), None);
        cx.default_global::<super::Overlays>().0.push(Bounds::new(
            gpui::point(px(200.0), px(0.0)),
            size(px(50.0), px(50.0)),
        ));
        assert_eq!(super::covered(rect, window, cx), None, "beside it");
        cx.default_global::<super::Overlays>().0.push(Bounds::new(
            gpui::point(px(110.0), px(60.0)),
            size(px(50.0), px(50.0)),
        ));
        assert_eq!(super::covered(rect, window, cx), None, "corner to corner");
        cx.default_global::<super::Overlays>().0.push(Bounds::new(
            gpui::point(px(90.0), px(40.0)),
            size(px(50.0), px(50.0)),
        ));
        assert_eq!(
            super::covered(rect, window, cx),
            Some(super::Covered::Overlay)
        );
        super::new_frame(cx);
        assert_eq!(super::covered(rect, window, cx), None, "a new frame");
    });
}

/// A file playing with two audio tracks, so the bar has its track menu.
fn report_with_tracks(shell: &Shell, cx: &mut VisualTestContext) {
    use player::ipc::{Track, TrackId, TrackKind, TrackList};
    report(shell, true, cx);
    let now = shell
        .services
        .read_with(cx, |s, _| s.now_playing().cloned())
        .unwrap();
    let track = |id: u16, lang: &str, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind: TrackKind::Audio,
        lang: Some(lang.into()),
        title: None,
        default: false,
        forced: false,
        external: false,
        selected,
    };
    let mut now = now;
    now.snapshot.tracks = TrackList {
        tracks: vec![track(1, "ja", true), track(2, "en", false)],
        truncated: false,
    };
    let event = Event::NowPlaying(Arc::new(now));
    shell.services.update(cx, |s, cx| s.apply(event, cx));
    draw(cx);
}

/// Draws a modal's container (`focus_trap`), and asks while it paints
/// whether a box would be covered, as the box does.
struct WithModal {
    trap: gpui::FocusHandle,
    seen: std::rc::Rc<std::cell::Cell<Option<super::Covered>>>,
    modal: bool,
}

impl gpui::Render for WithModal {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{
            InteractiveElement as _, ParentElement as _, Styled as _, prelude::FluentBuilder as _,
        };
        super::new_frame(cx);
        let seen = self.seen.clone();
        let rect = Bounds::new(gpui::point(px(500.0), px(300.0)), size(px(100.0), px(56.0)));
        gpui::div()
            .size_full()
            .when(self.modal, |d| {
                d.child(crate::ui::focus_trap(
                    gpui::div().id("modal").size(px(50.0)),
                    &self.trap,
                ))
            })
            .child(
                gpui::canvas(
                    |_, _, _| {},
                    move |_, (), window, cx| seen.set(super::covered(rect, window, cx)),
                )
                .size_full(),
            )
    }
}

/// A modal says so in the frame that draws it: its backdrop covers the
/// window, wherever its panel is.
#[gpui::test]
fn a_modal_covers_the_box_in_the_frame_it_is_drawn(cx: &mut TestAppContext) {
    let seen = std::rc::Rc::new(std::cell::Cell::new(None));
    let held = seen.clone();
    let (view, cx) = cx.add_window_view(move |_, cx| WithModal {
        trap: cx.focus_handle(),
        seen: held,
        modal: false,
    });
    draw(cx);
    assert_eq!(seen.get(), None);
    view.update(cx, |v, cx| {
        v.modal = true;
        cx.notify();
    });
    // One frame only: not the frame before's modal.
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert_eq!(seen.get(), Some(super::Covered::Overlay));
    view.update(cx, |v, cx| {
        v.modal = false;
        cx.notify();
    });
    draw(cx);
    assert_eq!(seen.get(), None, "gone with it");
}
