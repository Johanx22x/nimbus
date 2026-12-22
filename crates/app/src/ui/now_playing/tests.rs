// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Now playing bar over reports of what plays. Fictional names only.

use super::*;

#[test]
fn times_read_as_a_clock() {
    assert_eq!(clock(0), "0:00");
    assert_eq!(clock(59), "0:59");
    assert_eq!(clock(760), "12:40");
    assert_eq!(clock(3600), "1:00:00");
    assert_eq!(clock(3725), "1:02:05");
}

use std::sync::Arc;

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, size as gsize};
use player::ipc::{Track, TrackId};
use player::{Call, FakePlayer};

use crate::{
    i18n::I18n,
    images::ImageCache,
    prefs::Prefs,
    services::{
        PlayerState,
        playback::{NowPlaying, Playback, StoreSink},
        worker::Event,
    },
    settings::SettingsStore,
    ui::root::AppRoot,
};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
}

/// The shell at `width`, with services that play on a scripted player.
fn shell(
    width: f32,
    cx: &mut TestAppContext,
) -> (
    Entity<Services>,
    Arc<FakePlayer>,
    tempfile::TempDir,
    &mut VisualTestContext,
) {
    init(cx);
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
                playback,
            }),
            cx,
        );
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let held = services.clone();
    let (_root, vcx) = cx.add_window_view(|window, cx| AppRoot::new(images, held, window, cx));
    vcx.simulate_resize(gsize(px(width), px(800.0)));
    vcx.run_until_parked();
    (services, player, dir, vcx)
}

/// What plays: a 24-minute episode, 12:40 in, with two audio tracks
/// and one subtitle track.
fn playing(next: bool) -> Event {
    let track = |id: u16, kind, lang: &str, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind,
        lang: Some(lang.into()),
        title: None,
        default: false,
        forced: false,
        external: false,
        selected,
    };
    let mut snapshot = Snapshot::default();
    snapshot.title = Some("Example Anime – 4".into());
    snapshot.loaded = true;
    snapshot.running = true;
    snapshot.position = MediaTime::from_secs(760.0);
    snapshot.duration = MediaTime::from_secs(1432.0);
    snapshot.tracks = TrackList {
        tracks: vec![
            track(1, TrackKind::Audio, "ja", true),
            track(2, TrackKind::Audio, "en", false),
            track(1, TrackKind::Sub, "en", true),
        ],
        truncated: false,
    };
    Event::NowPlaying(Arc::new(NowPlaying {
        episode: Some(Episode::Chapter(domain::ids::ChapterId::from_raw(4))),
        next: next.then(|| domain::ids::ChapterId::from_raw(5)),
        snapshot,
        loading: None,
        stream: None,
    }))
}

fn report(services: &Entity<Services>, event: Event, cx: &mut VisualTestContext) {
    services.update(cx, |s, cx| s.apply(event, cx));
    cx.run_until_parked();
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

/// Nothing plays: no bar. A file loaded: the bar, its title and times.
/// It ends: the bar goes.
#[gpui::test]
fn the_bar_shows_while_a_file_plays(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1280.0, cx);
    assert!(cx.debug_bounds("now-playing").is_none());
    report(&services, playing(true), cx);
    assert!(cx.debug_bounds("now-playing").is_some());
    assert!(cx.debug_bounds("now-playing-title").is_some());
    assert!(cx.debug_bounds("now-playing-next").is_some());
    let ended = Event::NowPlaying(Arc::new(NowPlaying {
        episode: None,
        next: None,
        snapshot: Snapshot::default(),
        loading: None,
        stream: None,
    }));
    report(&services, ended, cx);
    assert!(cx.debug_bounds("now-playing").is_none());
}

/// The transport and Stop reach the player.
#[gpui::test]
fn the_buttons_reach_the_player(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1280.0, cx);
    report(&services, playing(false), cx);
    assert!(
        cx.debug_bounds("now-playing-next").is_none(),
        "no next episode"
    );
    click(cx, "now-playing-play");
    click(cx, "now-playing-small");
    click(cx, "now-playing-stop");
    let calls = player.calls();
    assert!(
        calls.contains(&Call::Control(Control::TogglePause)),
        "{calls:?}"
    );
    assert!(
        calls.contains(&Call::Control(Control::SmallWindow(true))),
        "{calls:?}"
    );
    assert!(calls.contains(&Call::Stop), "{calls:?}");
}

/// The bar is centred and never wider than its cap, even in a window
/// of 2560 px.
#[gpui::test]
fn the_bar_is_centred_and_capped(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(2560.0, cx);
    report(&services, playing(true), cx);
    let bar = bounds(cx, "now-playing");
    assert!(bar.size.width <= px(MAX_WIDTH) + px(0.5), "{bar:?}");
    let screen = bounds(cx, "screen");
    let left = bar.left() - screen.left();
    let right = screen.right() - bar.right();
    assert!((left - right).abs() < px(2.0), "{left:?} {right:?}");
}

/// In a narrow column the tools go under the seek bar; wide, beside the
/// transport.
#[gpui::test]
fn a_narrow_bar_stacks_its_rows(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(880.0, cx);
    report(&services, playing(true), cx);
    let bar = bounds(cx, "now-playing");
    assert!(bar.size.width < px(NARROW_BELOW), "{bar:?}");
    let stop = bounds(cx, "now-playing-stop");
    let seek = bounds(cx, "now-playing-at");
    assert!(stop.top() > seek.top(), "{stop:?} {seek:?}");
}

/// Wide, Stop sits on the row of the transport, above the seek bar.
#[gpui::test]
fn a_wide_bar_keeps_one_row(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    let stop = bounds(cx, "now-playing-stop");
    let play = bounds(cx, "now-playing-play");
    let seek = bounds(cx, "now-playing-at");
    assert!(stop.top() < seek.top(), "{stop:?} {seek:?}");
    assert!((stop.center().y - play.center().y).abs() < px(2.0));
}

/// The track menus list the file's tracks, and a pick reaches mpv.
#[gpui::test]
fn the_track_menus_list_the_tracks(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    click(cx, "now-playing-audio");
    assert!(cx.debug_bounds("now-playing-audio-option-1").is_some());
    click(cx, "now-playing-audio-option-1");
    let calls = player.calls();
    assert!(
        calls.contains(&Call::Control(Control::AudioTrack(TrackSelection::Id(
            TrackId::new(2).unwrap()
        )))),
        "{calls:?}"
    );
    click(cx, "now-playing-subtitles");
    click(cx, "now-playing-subtitles-option-0");
    assert!(
        player
            .calls()
            .contains(&Call::Control(Control::SubtitleTrack(TrackSelection::Off)))
    );
}

fn status(phase: StreamPhase, downloaded: Vec<std::ops::Range<u64>>) -> StreamStatus {
    StreamStatus {
        phase,
        len: 1_000_000,
        downloaded,
        position: 0,
        ahead: 2 * 1024 * 1024 + 300 * 1024,
        peers: 3,
        download_rate: 0,
    }
}

/// Spans close together are drawn as one; ranges past the file's end
/// are cut, and empty ones left out.
#[test]
fn downloaded_ranges_become_spans() {
    let s = status(
        StreamPhase::Buffering,
        vec![
            0..100_000,
            100_500..200_000,
            500_000..600_000,
            900_000..2_000_000,
            5..5,
        ],
    );
    assert_eq!(
        downloaded_spans(&s),
        vec![(0, 200_000), (500_000, 100_000), (900_000, 100_000)]
    );
    let many = status(
        StreamPhase::Buffering,
        (0..1000u64).map(|i| i * 1000 + 1..i * 1000 + 2).collect(),
    );
    assert!(downloaded_spans(&many).len() <= MAX_SPANS);
}

/// Each wait reads as its own line.
#[gpui::test]
fn each_wait_has_its_words(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let w = |p| phase_words(Some(&status(p, Vec::new())), cx).to_string();
        assert_eq!(phase_words(None, cx).as_ref(), "Starting");
        assert_eq!(w(StreamPhase::Metadata), "Fetching metadata");
        assert_eq!(w(StreamPhase::Connecting), "Connecting to peers");
        assert_eq!(w(StreamPhase::Paused), "Paused");
        assert_eq!(
            w(StreamPhase::Buffering).replace(['\u{2068}', '\u{2069}'], ""),
            "Buffering 2.3 of 4 MiB · 3 peers"
        );
    });
}

/// A stream on its way shows its title, where it stands and Cancel,
/// and none of the transport.
#[gpui::test]
fn a_loading_stream_shows_its_wait(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1280.0, cx);
    let loading = Event::NowPlaying(Arc::new(NowPlaying {
        episode: None,
        next: None,
        snapshot: Snapshot::default(),
        loading: Some(Loading {
            download: domain::ids::DownloadId::from_raw(1),
            title: "Example Anime – 4".into(),
            status: Some(status(StreamPhase::Connecting, Vec::new())),
        }),
        stream: None,
    }));
    report(&services, loading, cx);
    assert!(cx.debug_bounds("now-playing").is_some());
    assert!(cx.debug_bounds("now-playing-phase").is_some());
    assert!(cx.debug_bounds("now-playing-cancel").is_some());
    assert!(cx.debug_bounds("now-playing-play").is_none());
    click(cx, "now-playing-cancel");
}

/// While a stream is incomplete the seek bar shows what is in; a whole
/// file shows no strip.
#[gpui::test]
fn the_seek_bar_shows_what_is_downloaded(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1280.0, cx);
    let with = |phase| {
        let Event::NowPlaying(now) = playing(false) else {
            unreachable!()
        };
        let mut now = (*now).clone();
        now.stream = Some(status(phase, std::iter::once(0..400_000).collect()));
        Event::NowPlaying(Arc::new(now))
    };
    report(&services, with(StreamPhase::Buffering), cx);
    let strip = bounds(cx, "now-playing-downloaded");
    assert!(strip.size.width > px(100.0), "{strip:?}");
    report(&services, with(StreamPhase::Complete), cx);
    assert!(cx.debug_bounds("now-playing-downloaded").is_none());
}
