// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The bar over video in the window: its place, its keys, auto-hide,
//! the volume, fullscreen and seeks that never jump back. The video
//! subsurface has no Wayland here (`TestSurface`): the root shows the
//! video area as it does while the helper plays.

use super::*;

use gpui::{Modifiers, ScrollDelta, ScrollEvent, point};

use crate::{in_window::TestSurface, ui::video_controls::HIDE_AFTER};

/// The shell with a file playing in the window, and the session that
/// keeps the subsurface live.
fn video_shell(
    width: f32,
    cx: &mut TestAppContext,
) -> (
    Entity<Services>,
    Arc<FakePlayer>,
    tempfile::TempDir,
    Box<dyn player::FrameSink>,
    &mut VisualTestContext,
) {
    let surface = ::video::VideoSurface::without_wayland();
    let session = surface.sink();
    cx.update(|cx| cx.set_global(TestSurface(surface)));
    let (services, player, dir, cx) = shell(width, cx);
    report(&services, plays(&player, |_| {}), cx);
    (services, player, dir, session, cx)
}

/// What plays, as [`playing`] with a next episode, in the load the
/// player opened (opened on the first call), changed by `edit`.
fn plays(player: &FakePlayer, edit: impl FnOnce(&mut Snapshot)) -> Event {
    use player::Player as _;
    let load = player
        .calls()
        .into_iter()
        .find_map(|c| match c {
            Call::Open { load, .. } => Some(load),
            _ => None,
        })
        .unwrap_or_else(|| {
            player.script(FakeMedia::lasting(1432.0));
            let media = player::Media::new(
                player::Location::File("/srv/Example Anime - 04.mkv".into()),
                domain::media::Container::Matroska,
                "Example Anime – 4",
            )
            .unwrap();
            player.open(media).unwrap()
        });
    let Event::NowPlaying(now) = playing(true) else {
        unreachable!()
    };
    let mut now = (*now).clone();
    now.snapshot.load = Some(load);
    edit(&mut now.snapshot);
    Event::NowPlaying(Arc::new(now))
}

fn controls(player: &FakePlayer) -> Vec<Control> {
    player
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Control(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn root(cx: &mut VisualTestContext) -> Entity<AppRoot> {
    cx.update(|window, _| window.root::<AppRoot>().flatten().unwrap())
}

fn hidden(cx: &mut VisualTestContext) -> bool {
    let root = root(cx);
    root.read_with(cx, |r, _| r.video_bar_hidden())
}

/// The video takes the whole content column, down to the window's
/// foot, and the bar floats over its bottom; with no video the bar
/// keeps its own room under the screen.
#[gpui::test]
fn over_the_video_the_bar_floats_and_takes_no_room(cx: &mut TestAppContext) {
    let (_services, _player, _dir, _session, cx) = video_shell(1280.0, cx);
    let video = bounds(cx, "video");
    let screen = bounds(cx, "screen");
    let bar = bounds(cx, "now-playing");
    assert!(
        (video.bottom() - screen.bottom()).abs() < px(0.5),
        "no strip under the video: {video:?} in {screen:?}"
    );
    assert!(video.size.height >= px(799.0), "{video:?}");
    assert!(
        bar.top() > video.top() && bar.bottom() <= video.bottom(),
        "the bar is over the video: {bar:?} in {video:?}"
    );
    assert!(
        (bar.center().x - video.center().x).abs() < px(1.0),
        "centred"
    );
    assert!(cx.debug_bounds("now-playing-fullscreen").is_some());
}

/// The bar stays centred and within the window over the video, from a
/// narrow window to a wide one.
#[gpui::test]
fn the_bar_over_the_video_fits_narrow_and_wide(cx: &mut TestAppContext) {
    for width in [360.0, 2560.0] {
        let (_services, _player, _dir, _session, vcx) = video_shell(width, cx);
        let video = bounds(vcx, "video");
        let bar = bounds(vcx, "now-playing");
        assert!(
            bar.left() >= video.left() && bar.right() <= video.right(),
            "{width}: {bar:?} in {video:?}"
        );
        assert!(
            bar.size.width <= px(MAX_WIDTH) + px(0.5),
            "{width}: {bar:?}"
        );
        assert!((bar.center().x - video.center().x).abs() < px(1.0));
        let full = bounds(vcx, "now-playing-fullscreen");
        assert!(full.right() <= bar.right(), "{width}: {full:?}");
    }
}

/// Space, the arrows and m reach the player while video plays in the
/// window.
#[gpui::test]
fn the_keys_drive_the_player(cx: &mut TestAppContext) {
    let (_services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    cx.simulate_keystrokes("space");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("left");
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("m");
    let seek = |s: f64| Control::Seek {
        to: SeekTo::Absolute(MediaTime::from_secs(s).unwrap()),
        precision: SeekPrecision::Default,
    };
    assert_eq!(
        controls(&player),
        vec![
            Control::TogglePause,
            // From 12:40, the presses add up while mpv catches up.
            seek(765.0),
            seek(770.0),
            seek(765.0),
            Control::Volume(95.0),
            Control::Mute(true),
        ]
    );
    assert_eq!(
        Prefs::settings(&cx.app.borrow()).player.volume,
        Some(95),
        "the volume is kept for the next files"
    );
}

/// The keys leave a text field its keys: in the palette, space types.
#[gpui::test]
fn the_keys_leave_text_fields_alone(cx: &mut TestAppContext) {
    let (_services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    cx.simulate_keystrokes("ctrl-k");
    cx.simulate_keystrokes("a space left m");
    assert_eq!(controls(&player), Vec::<Control>::new());
}

/// With no video in the window, the keys do nothing to the player.
#[gpui::test]
fn without_video_in_the_window_the_keys_do_nothing(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1280.0, cx);
    report(&services, playing(true), cx);
    cx.simulate_keystrokes("space right m f");
    assert_eq!(controls(&player), Vec::<Control>::new());
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    assert!(cx.debug_bounds("now-playing-fullscreen").is_none());
}

/// f, Escape, the bar's button and a double-click: fullscreen with only
/// the video and the bar, and back.
#[gpui::test]
fn fullscreen_shows_only_the_video(cx: &mut TestAppContext) {
    let (services, _player, _dir, _session, cx) = video_shell(1280.0, cx);
    let full = |cx: &mut VisualTestContext| cx.update(|window, _| window.is_fullscreen());
    assert!(cx.debug_bounds("sidebar").is_some());
    cx.simulate_keystrokes("f");
    assert!(full(cx));
    assert!(cx.debug_bounds("sidebar").is_none(), "only the video");
    let video = bounds(cx, "video");
    assert!(video.left() < px(0.5), "{video:?}");
    cx.simulate_keystrokes("escape");
    assert!(!full(cx));
    assert!(cx.debug_bounds("sidebar").is_some());
    click(cx, "now-playing-fullscreen");
    assert!(full(cx));
    click(cx, "now-playing-fullscreen");
    assert!(!full(cx));
    let at = bounds(cx, "video").center() - point(px(0.0), px(200.0));
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(!full(cx), "a single click does not");
    let press = |n| gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: n,
        first_mouse: false,
    };
    let release = |n| gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: n,
    };
    cx.simulate_event(press(1));
    cx.simulate_event(release(1));
    cx.simulate_event(press(2));
    cx.simulate_event(release(2));
    cx.run_until_parked();
    assert!(full(cx), "a double-click");
    // The video ends: so does its fullscreen.
    report(
        &services,
        Event::NowPlaying(Arc::new(NowPlaying::default())),
        cx,
    );
    assert!(!full(cx));
}

/// While it plays, the bar hides after a quiet spell and shows again on
/// motion or a key; while paused it stays.
#[gpui::test]
fn the_bar_hides_while_the_video_plays_undisturbed(cx: &mut TestAppContext) {
    let (services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    let away = bounds(cx, "video").center() - point(px(0.0), px(200.0));
    cx.simulate_mouse_move(away, None, Modifiers::none());
    cx.run_until_parked();
    assert!(!hidden(cx));
    cx.executor()
        .advance_clock(HIDE_AFTER + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(hidden(cx), "hidden after a quiet spell");
    cx.simulate_mouse_move(away + point(px(5.0), px(0.0)), None, Modifiers::none());
    cx.run_until_parked();
    assert!(!hidden(cx), "motion shows it");
    cx.executor()
        .advance_clock(HIDE_AFTER + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(hidden(cx));
    cx.simulate_keystrokes("shift");
    cx.simulate_keystrokes("x");
    assert!(!hidden(cx), "a key shows it");
    // Paused: it stays.
    report(&services, plays(&player, |s| s.paused = true), cx);
    cx.executor().advance_clock(HIDE_AFTER * 4);
    cx.run_until_parked();
    assert!(!hidden(cx), "never hidden while paused");
}

/// The pointer on the bar keeps it shown.
#[gpui::test]
fn the_bar_stays_while_the_pointer_is_on_it(cx: &mut TestAppContext) {
    let (_services, _player, _dir, _session, cx) = video_shell(1280.0, cx);
    let on = bounds(cx, "now-playing-title").center();
    cx.simulate_mouse_move(on, None, Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(HIDE_AFTER * 3);
    cx.run_until_parked();
    assert!(!hidden(cx));
    // Off it, the wait starts.
    let away = bounds(cx, "video").center() - point(px(0.0), px(200.0));
    cx.simulate_mouse_move(away, None, Modifiers::none());
    cx.run_until_parked();
    cx.executor()
        .advance_clock(HIDE_AFTER + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(hidden(cx));
}

/// The volume button mutes; the wheel over the video steps the volume.
#[gpui::test]
fn the_volume_mutes_and_follows_the_wheel(cx: &mut TestAppContext) {
    let (_services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    click(cx, "now-playing-mute");
    let over = bounds(cx, "video").center() - point(px(0.0), px(200.0));
    cx.simulate_mouse_move(over, None, Modifiers::none());
    let wheel = |cx: &mut VisualTestContext, y: f32| {
        cx.simulate_event(ScrollEvent {
            position: over,
            delta: ScrollDelta::Lines(point(0.0, y)),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    wheel(cx, -1.0);
    wheel(cx, -1.0);
    wheel(cx, 1.0);
    assert_eq!(
        controls(&player),
        vec![
            Control::Mute(true),
            // A volume set unmutes.
            Control::Volume(95.0),
            Control::Mute(false),
            Control::Volume(90.0),
            Control::Volume(95.0),
        ]
    );
    assert!(cx.debug_bounds("now-playing-volume").is_some());
}

/// The thumb's place on the seek bar, as a share of the track.
fn thumb_share(cx: &mut VisualTestContext) -> f32 {
    let track = bounds(cx, "now-playing-seek-track");
    let thumb = bounds(cx, "now-playing-seek-thumb");
    let radius = px(crate::ui::slider::THUMB / 2.0);
    (thumb.center().x - track.left() - radius) / (track.size.width - radius * 2.0)
}

/// A click on the seek bar moves the thumb there and keeps it there
/// while mpv still reports the old position; then it follows mpv again.
#[gpui::test]
fn a_seek_never_jumps_back(cx: &mut TestAppContext) {
    let (services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    let track = bounds(cx, "now-playing-seek-track");
    let radius = px(crate::ui::slider::THUMB / 2.0);
    let at = point(
        track.left() + radius + (track.size.width - radius * 2.0) * 0.25,
        track.center().y,
    );
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    let target = 358.0;
    assert!(
        controls(&player).iter().any(|c| matches!(c, Control::Seek {
            to: SeekTo::Absolute(t),
            ..
        } if (t.as_secs() - target).abs() <= 1.0)),
        "{:?}",
        controls(&player)
    );
    let share = |cx: &mut VisualTestContext| (thumb_share(cx) - 0.25).abs() < 0.01;
    assert!(share(cx), "at the click: {}", thumb_share(cx));
    // mpv still says 12:40, seeking.
    report(&services, plays(&player, |s| s.seeking = true), cx);
    assert!(share(cx), "never back at 12:40: {}", thumb_share(cx));
    report(&services, plays(&player, |_| {}), cx);
    // The seek ended where it landed: the thumb follows mpv again.
    assert!(
        (thumb_share(cx) - 760.0 / 1432.0).abs() < 0.01,
        "{}",
        thumb_share(cx)
    );
}

/// A seek mpv never reports lets go of the thumb after a second.
#[gpui::test]
fn a_seek_never_reported_lets_go(cx: &mut TestAppContext) {
    let (services, player, _dir, _session, cx) = video_shell(1280.0, cx);
    cx.simulate_keystrokes("right");
    let bar = root(cx).read_with(cx, |r, _| r.now_playing().clone());
    assert_eq!(bar.read_with(cx, |b, _| b.seek_target()), Some(765.0));
    report(&services, plays(&player, |_| {}), cx);
    assert_eq!(bar.read_with(cx, |b, _| b.seek_target()), Some(765.0));
    cx.executor()
        .advance_clock(super::seek::SETTLE + Duration::from_millis(10));
    cx.run_until_parked();
    assert_eq!(bar.read_with(cx, |b, _| b.seek_target()), None);
}
