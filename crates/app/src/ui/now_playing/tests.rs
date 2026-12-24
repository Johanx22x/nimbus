// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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

use domain::ids::DownloadId;
use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, size as gsize};
use player::ipc::{Track, TrackId};
use player::{Call, FakeMedia, FakePlayer};

use crate::{
    i18n::I18n,
    images::ImageCache,
    prefs::Prefs,
    services::{
        PlayerState,
        playback::{Episode, NextEpisode, NowPlaying, Playback, StoreSink},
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
    let work = dir.path().join("Anime/Example Anime");
    std::fs::create_dir_all(&work).unwrap();
    for n in ["01", "02"] {
        std::fs::write(
            work.join(format!("Example Anime - {n}.mkv")),
            crate::services::scan::video::tests::mkv(),
        )
        .unwrap();
    }
    store
        .upsert_library(
            crate::services::scan::scan(
                &dir.path().join("Anime"),
                &crate::services::scan::KnownFiles::new(),
            )
            .unwrap(),
            domain::time::Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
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
        next: next.then(|| NextEpisode {
            number: None,
            title: None,
            source: NextSource::Chapter(domain::ids::ChapterId::from_raw(5)),
        }),
        resumed: false,
        cached: false,
        auto_next: true,
        keeps: crate::settings::PlayKeeps::Cache,
        snapshot,
        loading: None,
        stream: None,
        release: None,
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
        resumed: false,
        cached: false,
        auto_next: true,
        keeps: crate::settings::PlayKeeps::Cache,
        snapshot: Snapshot::default(),
        loading: None,
        stream: None,
        release: None,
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
        resumed: false,
        cached: false,
        auto_next: true,
        keeps: crate::settings::PlayKeeps::Cache,
        snapshot: Snapshot::default(),
        loading: Some(Loading {
            download: domain::ids::DownloadId::from_raw(1),
            title: "Example Anime – 4".into(),
            status: Some(status(StreamPhase::Connecting, Vec::new())),
            release: None,
        }),
        stream: None,
        release: None,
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

/// The services' playback, to play a library episode through.
fn playback(services: &Entity<Services>, cx: &mut VisualTestContext) -> Arc<Playback> {
    services.read_with(cx, |s, _| match s.player_state() {
        PlayerState::Ready { playback, .. } => Arc::clone(playback),
        other => panic!("{other:?}"),
    })
}

/// The library's episodes, in number order.
fn episodes(dir: &tempfile::TempDir) -> Vec<domain::ids::ChapterId> {
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let work = store.works(None).unwrap()[0].id;
    let mut chapters = store.chapters(work).unwrap();
    chapters.sort_by_key(|c| c.number);
    chapters.into_iter().map(|c| c.id).collect()
}

fn with(f: impl FnOnce(&mut NowPlaying)) -> Event {
    let Event::NowPlaying(now) = playing(true) else {
        unreachable!()
    };
    let mut now = (*now).clone();
    f(&mut now);
    Event::NowPlaying(Arc::new(now))
}

/// A real load of the first episode, for reports to name.
fn load(
    services: &Entity<Services>,
    player: &FakePlayer,
    dir: &tempfile::TempDir,
    cx: &mut VisualTestContext,
) -> LoadId {
    let first = episodes(dir)[0];
    player.script(FakeMedia::lasting(60.0));
    playback(services, cx)
        .play_chapter(first, "Example Anime – 1")
        .unwrap()
}

fn bar(services: &Entity<Services>, cx: &mut VisualTestContext) -> Entity<NowPlayingBar> {
    let _ = services;
    cx.update(|window, cx| {
        let root = window.root::<AppRoot>().flatten().expect("the root");
        root.read(cx).now_playing().clone()
    })
}

fn next_in(services: &Entity<Services>, cx: &mut VisualTestContext) -> Option<u64> {
    let bar = bar(services, cx);
    cx.update(|_, cx| bar.read(cx).next_in(cx))
}

fn opens(player: &FakePlayer) -> usize {
    player
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::Open { .. }))
        .count()
}

/// After an automatic resume, Start over counts down its 10 s and goes;
/// pressing it seeks to the beginning.
#[gpui::test]
fn start_over_counts_down_after_a_resume(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    report(
        &services,
        with(|n| {
            n.resumed = true;
            n.snapshot.load = Some(first);
        }),
        cx,
    );
    assert!(cx.debug_bounds("now-playing-start-over").is_some());
    let bar = bar(&services, cx);
    assert_eq!(cx.update(|_, cx| bar.read(cx).start_over_in(cx)), Some(10));
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| bar.read(cx).start_over_in(cx)), Some(6));
    assert!(cx.debug_bounds("now-playing-start-over").is_some());
    click(cx, "now-playing-start-over");
    assert!(
        player.calls().contains(&Call::Control(Control::Seek {
            to: SeekTo::Absolute(MediaTime::ZERO),
            precision: SeekPrecision::Default,
        })),
        "{:?}",
        player.calls()
    );
    assert!(
        cx.debug_bounds("now-playing-start-over").is_none(),
        "pressed"
    );

    let second = load(&services, &player, &dir, cx);
    report(
        &services,
        with(|n| {
            n.resumed = true;
            n.snapshot.load = Some(second);
        }),
        cx,
    );
    assert!(
        cx.debug_bounds("now-playing-start-over").is_some(),
        "a new load"
    );
    cx.executor().advance_clock(Duration::from_secs(11));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("now-playing-start-over").is_none(),
        "timed out"
    );

    let third = load(&services, &player, &dir, cx);
    report(&services, with(|n| n.snapshot.load = Some(third)), cx);
    assert!(
        cx.debug_bounds("now-playing-start-over").is_none(),
        "not resumed"
    );
}

/// Keep shows only while the episode is in the cache.
#[gpui::test]
fn keep_shows_for_a_cached_episode(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    assert!(cx.debug_bounds("now-playing-keep").is_none());
    report(&services, with(|n| n.cached = true), cx);
    assert!(cx.debug_bounds("now-playing-keep").is_some());
}

/// At the end of an episode with one after it, a 10 s countdown names
/// it, then plays it; the bar stays under the card.
#[gpui::test]
fn the_next_episode_follows_a_countdown(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let playback = playback(&services, cx);
    let [one, two] = episodes(&dir)[..] else {
        panic!("two episodes")
    };
    player.script(FakeMedia::lasting(60.0));
    playback.play_chapter(one, "Example Anime – 1").unwrap();
    player.advance(Duration::from_secs(61));
    let now = playback.current();
    assert!(now.snapshot.eof, "at the end");
    assert_eq!(
        now.next.as_ref().map(|n| n.source.clone()),
        Some(NextSource::Chapter(two))
    );
    report(&services, Event::NowPlaying(Arc::new(now)), cx);
    assert_eq!(now_number(&services, cx), Some("2".to_owned()));
    assert!(cx.debug_bounds("now-playing-next-card").is_some());
    assert!(cx.debug_bounds("now-playing-next-title").is_some());
    assert_eq!(next_in(&services, cx), Some(10));
    assert!(cx.debug_bounds("now-playing-play").is_some(), "the bar too");
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(next_in(&services, cx), Some(8));
    assert_eq!(opens(&player), 1, "not yet");
    player.script(FakeMedia::lasting(60.0));
    cx.executor().advance_clock(Duration::from_secs(9));
    cx.run_until_parked();
    assert_eq!(opens(&player), 2, "the next one opened");
    assert_eq!(playback.playing(), Some(Episode::Chapter(two)));
}

/// At the end of a stream of a batch that holds the next episode, the
/// card names Episode 7 and counts down to it, with Play now: no
/// release to pick, so never "No sure release" and Find episodes.
#[gpui::test]
fn the_end_of_a_batch_counts_down_to_its_next_file(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let playback = playback(&services, cx);
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let batch = crate::services::playback::tests::cached_batch(
        &store,
        &key,
        1,
        &["Example Anime - 06.mkv", "Example Anime - 07.mkv"],
        0,
        6,
    );
    let streamed = Episode::Streamed {
        download: batch,
        file: 0,
    };
    let next = playback.next_after(streamed).unwrap();
    let line = next
        .as_ref()
        .map(|n| cx.update(|_, cx| next::label(n, cx).replace(['\u{2068}', '\u{2069}'], "")));
    assert_eq!(line.as_deref(), Some("Episode 7"));
    let first = load(&services, &player, &dir, cx);
    report(
        &services,
        with(|n| {
            n.episode = Some(streamed);
            n.next = next;
            n.cached = true;
            n.snapshot.eof = true;
            n.snapshot.load = Some(first);
        }),
        cx,
    );
    assert_eq!(now_number(&services, cx), Some("7".to_owned()));
    assert!(cx.debug_bounds("now-playing-next-card").is_some());
    assert_eq!(next_in(&services, cx), Some(10), "a countdown");
    assert!(cx.debug_bounds("now-playing-next-now").is_some());
    assert!(cx.debug_bounds("now-playing-next-find").is_none());
}

/// Cancel ends the countdown and the bar comes back; nothing more opens.
#[gpui::test]
fn the_countdown_can_be_cancelled(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    let at_end = with(|n| {
        n.snapshot.eof = true;
        n.snapshot.load = Some(first);
    });
    report(&services, at_end.clone(), cx);
    assert!(cx.debug_bounds("now-playing-next-left").is_some());
    click(cx, "now-playing-next-cancel");
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    assert!(cx.debug_bounds("now-playing-next-card").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
    cx.executor().advance_clock(Duration::from_secs(10));
    report(&services, at_end, cx);
    assert!(
        cx.debug_bounds("now-playing-next-left").is_none(),
        "stays cancelled"
    );
    assert_eq!(opens(&player), 1, "nothing more opened");
}

/// Play now does not wait for the count; seeking back from the end
/// ends the countdown.
#[gpui::test]
fn play_now_and_seeking_back(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    let at_end = |eof| {
        with(move |n| {
            n.snapshot.eof = eof;
            n.snapshot.load = Some(first);
        })
    };
    report(&services, at_end(true), cx);
    assert!(cx.debug_bounds("now-playing-next-now").is_some());
    report(&services, at_end(false), cx);
    assert!(
        cx.debug_bounds("now-playing-next-left").is_none(),
        "seeked back"
    );
    report(&services, at_end(true), cx);
    assert_eq!(
        next_in(&services, cx),
        Some(10),
        "a later end starts it again"
    );
    player.script(FakeMedia::lasting(60.0));
    click(cx, "now-playing-next-now");
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    assert_eq!(opens(&player), 2, "the next one opened at once");
}

fn now_number(services: &Entity<Services>, cx: &mut VisualTestContext) -> Option<String> {
    services.read_with(cx, |s, _| {
        s.now_playing()
            .and_then(|n| n.next.as_ref().and_then(|n| n.number))
            .map(|n| n.to_string())
    })
}

#[gpui::test]
fn the_next_episode_is_named(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let next = |number: Option<u32>, title: Option<&str>| NextEpisode {
            number: number.and_then(domain::library::Number::whole),
            title: title.map(str::to_owned),
            source: NextSource::Find,
        };
        let shown = |n: &NextEpisode| next::label(n, cx).replace(['\u{2068}', '\u{2069}'], "");
        assert_eq!(shown(&next(None, None)), "Next episode");
        assert_eq!(shown(&next(Some(5), None)), "Episode 5");
        assert_eq!(
            shown(&next(Some(5), Some("The Kite Returns"))),
            "Episode 5 · The Kite Returns"
        );
    });
}

/// Two ranges joined where the first does not start at 0 span from the
/// first's start to the second's end.
#[test]
fn joined_spans_keep_their_start() {
    let s = status(
        StreamPhase::Buffering,
        vec![300_000..400_000, 400_200..450_000],
    );
    assert_eq!(downloaded_spans(&s), vec![(300_000, 150_000)]);
}

/// A track is named by its language and title, either one, or its
/// number.
#[gpui::test]
fn tracks_are_named(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert_eq!(
            track_label(Some("ja"), Some("Stereo"), 1, cx).as_ref(),
            "JA · Stereo"
        );
        assert_eq!(track_label(Some("en"), None, 2, cx).as_ref(), "EN");
        assert_eq!(
            track_label(None, Some("Commentary"), 3, cx).as_ref(),
            "Commentary"
        );
        assert_eq!(
            track_label(None, None, 4, cx).replace(['\u{2068}', '\u{2069}'], ""),
            "Track 4"
        );
    });
}

/// Seconds of a media time, rounded down, never negative.
#[test]
fn media_times_in_whole_seconds() {
    assert_eq!(secs_of(MediaTime::from_secs(760.9).unwrap()), 760);
    assert_eq!(secs_of(MediaTime::ZERO), 0);
    assert_eq!(secs_of(MediaTime::from_secs(2.0).unwrap()), 2);
}

/// With the next episode turned off in Settings → Player, the end of an
/// episode starts no countdown.
#[gpui::test]
fn no_countdown_when_the_next_episode_is_off(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    report(
        &services,
        with(|n| {
            n.snapshot.eof = true;
            n.snapshot.load = Some(first);
            n.auto_next = false;
        }),
        cx,
    );
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
}

/// Play with no mpv opens the "mpv needed" dialog; "Open player
/// settings" closes it and goes to Settings.
#[gpui::test]
fn play_without_mpv_opens_the_mpv_dialog(cx: &mut TestAppContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let held = services.clone();
    let (_root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, held, window, cx));
    cx.simulate_resize(gsize(px(1280.0), px(800.0)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("mpv-needed-backdrop").is_none());
    services.update(cx, |s, cx| {
        s.play_chapter(
            domain::ids::ChapterId::from_raw(1),
            "Example Anime – 1".into(),
            cx,
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mpv-needed-backdrop").is_some());
    assert!(
        cx.debug_bounds("now-playing").is_none(),
        "the dialog says it, not the bar"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("mpv-needed-backdrop").is_none(),
        "Escape closes it"
    );
}

/// "Check again" in the "mpv needed" dialog looks for mpv again: still
/// missing, the dialog stays; found, it closes.
#[gpui::test]
fn check_again_in_the_mpv_dialog_closes_it_once_mpv_is_found(cx: &mut TestAppContext) {
    use crate::services::fake_player::{Looks, setup, take};
    init(cx);
    let looks = Looks::new(false);
    let db = tempfile::tempdir().unwrap();
    let store = storage::Store::open(db.path().join("library.sqlite3")).unwrap();
    let mut events = None;
    let services = cx.new(|_| {
        let mut s = Services::detached();
        events = Some(s.fake_player_looks(store, &looks));
        s
    });
    let events = events.unwrap();
    services.update(cx, |s, _| s.start_playback(setup(true)));
    take(&services, &events, true, cx);
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let held = services.clone();
    let (_root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, held, window, cx));
    cx.simulate_resize(gsize(px(1280.0), px(800.0)));
    cx.run_until_parked();
    services.update(cx, |s, cx| {
        s.play_chapter(
            domain::ids::ChapterId::from_raw(1),
            "Example Anime – 1".into(),
            cx,
        );
        cx.notify();
    });
    take(&services, &events, false, cx);
    assert!(cx.debug_bounds("mpv-needed-backdrop").is_some());

    click(cx, "mpv-needed-check-again");
    take(&services, &events, true, cx);
    assert_eq!(looks.setups().len(), 2);
    assert!(
        cx.debug_bounds("mpv-needed-backdrop").is_some(),
        "still missing"
    );

    looks.find(true);
    click(cx, "mpv-needed-check-again");
    take(&services, &events, true, cx);
    assert_eq!(looks.setups().len(), 3);
    assert!(
        cx.debug_bounds("mpv-needed-backdrop").is_none(),
        "found: it closes"
    );
}

/// With "Ask when it ends", the end of a cached episode asks to keep it;
/// No puts the bar back, and a library episode never asks.
#[gpui::test]
fn the_end_of_a_cached_episode_asks_to_keep_it(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    let at_end = |cached| {
        with(move |n| {
            n.snapshot.eof = true;
            n.snapshot.load = Some(first);
            n.episode = Some(Episode::Streamed {
                download: domain::ids::DownloadId::from_raw(1),
                file: 0,
            });
            n.cached = cached;
            n.keeps = crate::settings::PlayKeeps::Ask;
        })
    };
    report(&services, at_end(false), cx);
    assert!(
        cx.debug_bounds("now-playing-keep-ask").is_none(),
        "not cached"
    );
    report(&services, at_end(true), cx);
    assert!(cx.debug_bounds("now-playing-keep-ask").is_some());
    assert!(cx.debug_bounds("now-playing-keep-yes").is_some());
    click(cx, "now-playing-keep-no");
    assert!(cx.debug_bounds("now-playing-keep-ask").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
    report(&services, at_end(true), cx);
    assert!(
        cx.debug_bounds("now-playing-keep-ask").is_none(),
        "answered"
    );
}

/// The release of the fictional stream the pick line tests play.
fn example_release() -> Release {
    Release::from_name(
        "[Example Subs] Example Anime - 04 [1080p][Sub EN]",
        Some(12),
    )
}

/// A stream of download 7 playing, picked as `release`.
fn streamed(release: Option<Release>) -> Event {
    with(move |n| {
        n.episode = Some(Episode::Streamed {
            download: DownloadId::from_raw(7),
            file: 0,
        });
        n.next = None;
        n.release = release;
    })
}

/// Download 7 on its way, picked as `release`.
fn loading_stream(release: Option<Release>) -> Event {
    Event::NowPlaying(Arc::new(NowPlaying {
        loading: Some(Loading {
            download: DownloadId::from_raw(7),
            title: "Example Anime – 4".into(),
            status: Some(status(StreamPhase::Connecting, Vec::new())),
            release,
        }),
        ..NowPlaying::default()
    }))
}

/// The release list of the fictional anime, as Change opens it.
fn example_list() -> crate::ui::find_episodes::OpenFindEpisodes {
    crate::ui::find_episodes::OpenFindEpisodes {
        title: "Example Anime".into(),
        titles: crate::feeds::find::tests::titles("Example Anime"),
        local: None,
        remote: None,
        format: None,
        episodes: Some(12),
        episode: domain::episode::EpisodeNumber::whole(4),
        unsure: None,
        auto: None,
        from: None,
    }
}

/// The root offers Change for `download`.
fn offer_change(download: i64, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let root = window.root::<AppRoot>().flatten().expect("the root");
        root.update(cx, |r, cx| {
            r.offer_change(DownloadId::from_raw(download), example_list());
            cx.notify();
        });
    });
    cx.run_until_parked();
}

/// How many times the bar asked for Change.
fn changes(cx: &mut VisualTestContext) -> std::rc::Rc<std::cell::Cell<usize>> {
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = seen.clone();
    let bar = cx.update(|window, cx| {
        let root = window.root::<AppRoot>().flatten().expect("the root");
        root.read(cx).now_playing().clone()
    });
    cx.update(|_, cx| {
        cx.subscribe(&bar, move |_, event: &NowPlayingEvent, _| {
            assert!(matches!(event, NowPlayingEvent::Change(_)), "{event:?}");
            count.set(count.get() + 1);
        })
        .detach();
    });
    seen
}

/// The pick line names the release in data: its group, resolution,
/// subtitles and seeders, each only when known.
#[gpui::test]
fn the_pick_line_is_data(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let line = |r: &Release| pick_line(r, cx).map(|l| l.replace(['\u{2068}', '\u{2069}'], ""));
        assert_eq!(
            line(&example_release()).as_deref(),
            Some("[Example Subs] · 1080p · Sub EN · 12 seeders")
        );
        let bare = Release {
            seeders: Some(1),
            ..Release::default()
        };
        assert_eq!(line(&bare).as_deref(), Some("1 seeder"));
        assert_eq!(line(&Release::default()), None);
    });
}

/// A stream picked from a list shows its pick line and Change, which
/// asks the root for the list; a library episode shows neither.
#[gpui::test]
fn a_picked_stream_shows_its_release_and_change(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    let asked = changes(cx);
    offer_change(7, cx);
    report(&services, playing(true), cx);
    assert!(cx.debug_bounds("now-playing-pick").is_none(), "library");
    assert!(cx.debug_bounds("now-playing-change").is_none(), "library");
    report(&services, streamed(Some(example_release())), cx);
    let title = bounds(cx, "now-playing-title");
    let pick = bounds(cx, "now-playing-pick");
    assert!(pick.top() >= title.bottom() - px(0.5), "{title:?} {pick:?}");
    click(cx, "now-playing-change");
    assert_eq!(asked.get(), 1);
    // Nothing known of the release: no line, Change still.
    report(&services, streamed(None), cx);
    assert!(cx.debug_bounds("now-playing-pick").is_none());
    assert!(cx.debug_bounds("now-playing-change").is_some());
}

/// Change shows only for the stream the root can open the list of.
#[gpui::test]
fn change_is_for_the_stream_offered(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, streamed(Some(example_release())), cx);
    assert!(cx.debug_bounds("now-playing-pick").is_some());
    assert!(
        cx.debug_bounds("now-playing-change").is_none(),
        "none offered"
    );
    offer_change(8, cx);
    assert!(cx.debug_bounds("now-playing-change").is_none(), "another");
    offer_change(7, cx);
    assert!(cx.debug_bounds("now-playing-change").is_some());
}

/// While the stream loads its pick line shows, and Change beside
/// Cancel; the loading shows over what still plays.
#[gpui::test]
fn a_loading_stream_offers_change_beside_cancel(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    let asked = changes(cx);
    offer_change(7, cx);
    report(&services, playing(true), cx);
    let Event::NowPlaying(over) = loading_stream(Some(example_release())) else {
        unreachable!()
    };
    let Event::NowPlaying(plays) = playing(true) else {
        unreachable!()
    };
    let both = NowPlaying {
        loading: over.loading.clone(),
        ..(*plays).clone()
    };
    report(&services, Event::NowPlaying(Arc::new(both)), cx);
    assert!(cx.debug_bounds("now-playing-phase").is_some());
    assert!(cx.debug_bounds("now-playing-pick").is_some());
    assert!(
        cx.debug_bounds("now-playing-play").is_none(),
        "the wait shows"
    );
    let change = bounds(cx, "now-playing-change");
    let cancel = bounds(cx, "now-playing-cancel");
    assert!((change.center().y - cancel.center().y).abs() < px(2.0));
    assert!(change.right() <= cancel.left());
    click(cx, "now-playing-change");
    assert_eq!(asked.get(), 1);
}

/// `inner` lies within `outer`, give or take half a pixel.
fn within(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    let e = px(0.5);
    inner.left() >= outer.left() - e
        && inner.right() <= outer.right() + e
        && inner.top() >= outer.top() - e
        && inner.bottom() <= outer.bottom() + e
}

/// At `width` the bar with a pick line and Change, playing or loading,
/// fits its column, centred and capped, with every control in it.
fn a_picked_stream_fits_at(width: f32, cx: &mut TestAppContext) {
    {
        let (services, _player, _dir, cx) = shell(width, cx);
        offer_change(7, cx);
        for (event, controls) in [
            (
                streamed(Some(example_release())),
                &[
                    "now-playing-title",
                    "now-playing-pick",
                    "now-playing-change",
                    "now-playing-play",
                    "now-playing-stop",
                ][..],
            ),
            (
                loading_stream(Some(example_release())),
                &[
                    "now-playing-title",
                    "now-playing-pick",
                    "now-playing-change",
                    "now-playing-cancel",
                ][..],
            ),
        ] {
            report(&services, event, cx);
            let bar = bounds(cx, "now-playing");
            let screen = bounds(cx, "screen");
            assert!(
                bar.size.width <= px(MAX_WIDTH) + px(0.5),
                "{width}: {bar:?}"
            );
            assert!(within(bar, screen), "{width}: {bar:?} {screen:?}");
            let (left, right) = (bar.left() - screen.left(), screen.right() - bar.right());
            assert!(
                (left - right).abs() < px(2.0),
                "{width}: {left:?} {right:?}"
            );
            for id in controls {
                let b = bounds(cx, id);
                assert!(within(b, bar), "{width}: {id} {b:?} out of {bar:?}");
            }
        }
    }
}

#[gpui::test]
fn a_picked_stream_fits_at_360(cx: &mut TestAppContext) {
    a_picked_stream_fits_at(360.0, cx);
}

#[gpui::test]
fn a_picked_stream_fits_at_2560(cx: &mut TestAppContext) {
    a_picked_stream_fits_at(2560.0, cx);
}

/// While one-click Play picks, the bar says which episode for.
#[gpui::test]
fn finding_says_the_episode(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let words = |n| {
            finding_words(n, cx)
                .replace(['\u{2068}', '\u{2069}'], "")
                .clone()
        };
        assert_eq!(
            words(domain::episode::EpisodeNumber::whole(5)),
            "Finding a release for Episode 5"
        );
        assert_eq!(words(None), "Finding a release");
    });
}

/// The bar alone in a window `width` wide, over services with nothing
/// playing: what the root tells it is set by hand.
fn bar_alone(
    width: f32,
    cx: &mut TestAppContext,
) -> (Entity<NowPlayingBar>, &mut VisualTestContext) {
    init(cx);
    let services = cx.new(|_| Services::detached());
    let (bar, cx) = cx.add_window_view(|_, cx| NowPlayingBar::new(services, cx));
    cx.simulate_resize(gsize(px(width), px(400.0)));
    bar.update(cx, |b, cx| {
        b.set_column(px(width));
        b.set_finding(Some(Finding {
            title: "Example Anime".into(),
            episode: domain::episode::EpisodeNumber::whole(4),
        }));
        cx.notify();
    });
    cx.run_until_parked();
    (bar, cx)
}

/// What the bar asked of its host, in order.
fn asked_of(
    bar: &Entity<NowPlayingBar>,
    cx: &mut VisualTestContext,
) -> std::rc::Rc<std::cell::RefCell<Vec<NowPlayingEvent>>> {
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    cx.update(|_, cx| {
        cx.subscribe(bar, move |_, event: &NowPlayingEvent, _| {
            log.borrow_mut().push(*event);
        })
        .detach();
    });
    seen
}

/// While one-click Play picks, the bar shows a spinner, the work and
/// what it finds, over what plays; Change asks for the list instead,
/// Cancel to stop.
#[gpui::test]
fn finding_offers_the_list_and_cancel(cx: &mut TestAppContext) {
    let (bar, cx) = bar_alone(1280.0, cx);
    let asked = asked_of(&bar, cx);
    assert!(cx.debug_bounds("now-playing-title").is_some());
    assert!(cx.debug_bounds("now-playing-phase").is_some());
    assert!(cx.debug_bounds("now-playing-play").is_none());
    click(cx, "now-playing-change");
    click(cx, "now-playing-cancel");
    assert_eq!(
        *asked.borrow(),
        [NowPlayingEvent::ChooseInstead, NowPlayingEvent::CancelFind]
    );
    bar.update(cx, |b, cx| {
        b.set_finding(None);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("now-playing").is_none(), "nothing plays");
}

/// Each failure reads as its own words, never the error's own text.
#[gpui::test]
fn each_failure_has_its_words(cx: &mut TestAppContext) {
    use crate::services::downloads::DownloadError;
    use torrent::EngineError;
    init(cx);
    cx.update(|cx| {
        let play = |e: PlaybackError| play_error_words(&e, cx).to_string();
        assert_eq!(
            play(PlaybackError::NotFound),
            "This episode is no longer on disk"
        );
        assert_eq!(
            play(PlaybackError::NotPlayable),
            "This file can't be played"
        );
        assert_eq!(
            play(PlaybackError::Stream(DownloadError::Engine(
                EngineError::NotPlayable
            ))),
            "This file can't be played"
        );
        assert_eq!(
            play(PlaybackError::Player),
            "mpv could not play the episode"
        );
        assert_eq!(play(PlaybackError::Store), "The library could not be read");
        for slow in [EngineError::StreamTimeout, EngineError::MetadataTimeout] {
            assert_eq!(
                play(PlaybackError::Stream(DownloadError::Engine(slow))),
                "The episode took too long to start"
            );
        }
        let full = || DownloadError::NoSpace {
            needed: 2,
            available: 1,
        };
        assert_eq!(
            play(PlaybackError::Stream(full())),
            "There is not enough free space"
        );
        assert_eq!(
            play(PlaybackError::Stream(DownloadError::Engine(
                EngineError::NoSpace {
                    needed: 2,
                    available: 1
                }
            ))),
            "There is not enough free space"
        );
        assert_eq!(
            play(PlaybackError::Stream(DownloadError::NotFound)),
            "The episode could not be streamed"
        );
        let keep = |e: DownloadError| keep_error_words(&e, cx).to_string();
        assert_eq!(
            keep(DownloadError::NotFound),
            "The episode could not be kept"
        );
        assert_eq!(keep(full()), "There is not enough free space");
        assert_eq!(
            keep(DownloadError::Engine(EngineError::NoSpace {
                needed: 2,
                available: 1
            })),
            "There is not enough free space"
        );
    });
}

/// `error`, as the services report it, for what `asked` was.
fn failed(
    services: &Entity<Services>,
    asked: Option<DownloadId>,
    error: PlaybackError,
    cx: &mut VisualTestContext,
) {
    services.update(cx, |s, cx| {
        s.set_play_asked(crate::services::PlayAsked {
            title: Some("Example Anime – 4".into()),
            stream: asked,
        });
        s.apply(Event::PlayFailed(Arc::new(error)), cx);
    });
    cx.run_until_parked();
}

fn timed_out() -> PlaybackError {
    PlaybackError::Stream(crate::services::downloads::DownloadError::Engine(
        torrent::EngineError::StreamTimeout,
    ))
}

/// A stream that failed says why under its title, with Change and
/// Dismiss; Dismiss puts away that failure, and the next one shows.
#[gpui::test]
fn a_failed_stream_says_why(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    let asked = changes(cx);
    offer_change(7, cx);
    failed(&services, Some(DownloadId::from_raw(7)), timed_out(), cx);
    assert!(cx.debug_bounds("now-playing-error").is_some());
    assert!(cx.debug_bounds("now-playing-title").is_some());
    assert!(cx.debug_bounds("now-playing-play").is_none());
    click(cx, "now-playing-dismiss");
    assert!(cx.debug_bounds("now-playing").is_none(), "nothing plays");
    failed(&services, Some(DownloadId::from_raw(7)), timed_out(), cx);
    assert!(cx.debug_bounds("now-playing-error").is_some(), "a new one");
    // Last: the list it opens covers the window.
    click(cx, "now-playing-change");
    assert_eq!(asked.get(), 1);
}

/// A library episode that failed has no Change; a failure over what
/// plays gives the bar back once dismissed.
#[gpui::test]
fn a_failure_over_what_plays(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    offer_change(7, cx);
    report(&services, playing(true), cx);
    failed(&services, None, PlaybackError::NotPlayable, cx);
    assert!(cx.debug_bounds("now-playing-error").is_some());
    assert!(cx.debug_bounds("now-playing-change").is_none(), "no stream");
    click(cx, "now-playing-dismiss");
    assert!(cx.debug_bounds("now-playing-error").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
}

/// A cancel, or a play another replaced, is no failure.
#[gpui::test]
fn a_cancel_shows_no_failure(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    let cancelled = || {
        PlaybackError::Stream(crate::services::downloads::DownloadError::Engine(
            torrent::EngineError::Cancelled,
        ))
    };
    failed(&services, Some(DownloadId::from_raw(7)), cancelled(), cx);
    assert!(cx.debug_bounds("now-playing").is_none());
    failed(
        &services,
        Some(DownloadId::from_raw(7)),
        PlaybackError::Replaced,
        cx,
    );
    assert!(cx.debug_bounds("now-playing").is_none());
}

/// Keep that failed says so over the episode playing, named by its
/// title; Dismiss gives the bar back.
#[gpui::test]
fn a_failed_keep_says_so(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, streamed(None), cx);
    services.update(cx, |s, cx| {
        s.apply(
            Event::KeepFailed(Arc::new(
                crate::services::downloads::DownloadError::NotFound,
            )),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("now-playing-error").is_some());
    assert!(cx.debug_bounds("now-playing-change").is_none());
    click(cx, "now-playing-dismiss");
    assert!(cx.debug_bounds("now-playing-error").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
}

/// At `width` a failed stream's bar, with Change and Dismiss, fits its
/// column, centred and capped.
fn a_failure_fits_at(width: f32, cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(width, cx);
    offer_change(7, cx);
    failed(&services, Some(DownloadId::from_raw(7)), timed_out(), cx);
    let bar = bounds(cx, "now-playing");
    let screen = bounds(cx, "screen");
    assert!(
        bar.size.width <= px(MAX_WIDTH) + px(0.5),
        "{width}: {bar:?}"
    );
    assert!(within(bar, screen), "{width}: {bar:?} {screen:?}");
    let (left, right) = (bar.left() - screen.left(), screen.right() - bar.right());
    assert!(
        (left - right).abs() < px(2.0),
        "{width}: {left:?} {right:?}"
    );
    for id in [
        "now-playing-title",
        "now-playing-error",
        "now-playing-change",
        "now-playing-dismiss",
    ] {
        let b = bounds(cx, id);
        assert!(within(b, bar), "{width}: {id} {b:?} out of {bar:?}");
    }
}

#[gpui::test]
fn a_failure_fits_at_360(cx: &mut TestAppContext) {
    a_failure_fits_at(360.0, cx);
}

#[gpui::test]
fn a_failure_fits_at_2560(cx: &mut TestAppContext) {
    a_failure_fits_at(2560.0, cx);
}

/// The element id of the control with keyboard focus, as the
/// accessibility tree reports it: the control is named for a screen
/// reader.
fn focused(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let json = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let key = tree["gpui_focus"].as_str()?;
    let element = tree["nodes"][key]["element_id"].as_str()?;
    Some(
        element
            .strip_prefix("Name(\"")
            .and_then(|e| e.strip_suffix("\")"))
            .unwrap_or(element)
            .to_owned(),
    )
}

/// The role and label of the control `id`, for a screen reader.
fn named(cx: &mut VisualTestContext, id: &str) -> (String, Option<String>) {
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("a tree was built");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let element = format!("Name({id:?})");
    let node = tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .find(|n| n["element_id"].as_str() == Some(element.as_str()))
        .unwrap_or_else(|| panic!("{id} has no node"));
    (
        node["aria"]["role"].as_str().unwrap_or_default().to_owned(),
        node["aria"]["label"].as_str().map(str::to_owned),
    )
}

/// Tab from the page until `id` has focus.
fn tab_to(cx: &mut VisualTestContext, id: &str) {
    for _ in 0..40 {
        cx.simulate_keystrokes("tab");
        if focused(cx).as_deref() == Some(id) {
            return;
        }
    }
    panic!("Tab never reached {id}");
}

/// The bar's controls, one Tab after another from Play on.
fn tab_order(cx: &mut VisualTestContext, stops: usize) -> Vec<String> {
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    tab_to(cx, "now-playing-play");
    let mut out = vec!["now-playing-play".to_owned()];
    for _ in 1..stops {
        cx.simulate_keystrokes("tab");
        out.push(focused(cx).unwrap_or_default());
    }
    out
}

fn press_enter(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
}

/// Wide, Tab walks the bar's row left to right, then the seek bar.
#[gpui::test]
fn tab_walks_a_wide_bar_as_drawn(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, with(|n| n.cached = true), cx);
    assert_eq!(
        tab_order(cx, 10),
        [
            "now-playing-play",
            "now-playing-next",
            "now-playing-keep",
            "now-playing-audio",
            "now-playing-subtitles",
            "now-playing-mute",
            "now-playing-volume-thumb",
            "now-playing-stop",
            "now-playing-small",
            "now-playing-seek-thumb",
        ]
    );
}

/// Narrow, the tools sit under the seek bar, and Tab reaches them after
/// it.
#[gpui::test]
fn tab_walks_a_narrow_bar_as_drawn(cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(880.0, cx);
    report(&services, playing(true), cx);
    assert_eq!(
        tab_order(cx, 9),
        [
            "now-playing-play",
            "now-playing-next",
            "now-playing-seek-thumb",
            "now-playing-audio",
            "now-playing-subtitles",
            "now-playing-mute",
            "now-playing-volume-thumb",
            "now-playing-stop",
            "now-playing-small",
        ]
    );
}

/// The bar's controls are named for a screen reader by their words, or
/// by what an icon stands for.
#[gpui::test]
fn the_bar_is_named_for_a_screen_reader(cx: &mut TestAppContext) {
    use crate::i18n::Translate as _;
    let (services, _player, _dir, cx) = shell(1440.0, cx);
    report(&services, with(|n| n.cached = true), cx);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let t = |cx: &mut VisualTestContext, key: &str| Some(cx.update(|_, cx| cx.t(key).to_string()));
    let pause = t(cx, "now-playing-pause");
    assert_eq!(named(cx, "now-playing-play"), ("Button".into(), pause));
    let keep = t(cx, "now-playing-keep");
    assert_eq!(named(cx, "now-playing-keep"), ("Button".into(), keep));
    let audio = t(cx, "now-playing-audio");
    assert_eq!(named(cx, "now-playing-audio"), ("ComboBox".into(), audio));
    let seek = t(cx, "now-playing-seek");
    assert_eq!(named(cx, "now-playing-seek-thumb"), ("Slider".into(), seek));
}

/// Enter on a focused button presses it: Play pauses, Stop stops.
#[gpui::test]
fn enter_presses_the_bar_buttons(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    tab_to(cx, "now-playing-play");
    press_enter(cx);
    assert!(
        player
            .calls()
            .contains(&Call::Control(Control::TogglePause)),
        "{:?}",
        player.calls()
    );
    tab_to(cx, "now-playing-stop");
    press_enter(cx);
    assert!(player.calls().contains(&Call::Stop), "{:?}", player.calls());
}

/// The countdown's Cancel works from the keyboard too.
#[gpui::test]
fn enter_cancels_the_countdown(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let first = load(&services, &player, &dir, cx);
    report(
        &services,
        with(|n| {
            n.snapshot.eof = true;
            n.snapshot.load = Some(first);
        }),
        cx,
    );
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    tab_to(cx, "now-playing-next-cancel");
    press_enter(cx);
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    assert!(cx.debug_bounds("now-playing-play").is_some());
}

/// A track menu opens from the keyboard and Escape closes it, focus
/// staying on it and nothing picked.
#[gpui::test]
fn escape_closes_a_track_menu(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    tab_to(cx, "now-playing-audio");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("now-playing-audio-menu").is_some());
    cx.simulate_keystrokes("down escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("now-playing-audio-menu").is_none());
    assert_eq!(focused(cx).as_deref(), Some("now-playing-audio"));
    assert!(
        !player
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Control(Control::AudioTrack(_)))),
        "{:?}",
        player.calls()
    );
}

/// The arrows on the focused seek bar seek, by a second.
#[gpui::test]
fn the_arrows_seek(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(&services, playing(true), cx);
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    tab_to(cx, "now-playing-seek-thumb");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let to = MediaTime::from_secs(761.0).unwrap();
    assert!(
        player.calls().contains(&Call::Control(Control::Seek {
            to: SeekTo::Absolute(to),
            precision: SeekPrecision::Default,
        })),
        "{:?}",
        player.calls()
    );
}

/// A cached stream with Change, Keep and two track menus whose tracks
/// carry long titles: at `width` none of the bar's controls overlaps
/// another, and the title keeps some room.
fn long_tracks_overlap_nothing_at(width: f32, cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(width, cx);
    offer_change(7, cx);
    let Event::NowPlaying(now) = streamed(Some(example_release())) else {
        unreachable!()
    };
    let mut now = (*now).clone();
    now.cached = true;
    now.snapshot.title = Some("Example Anime With A Rather Long Title 3rd Season – 4".into());
    let track = |id: u16, kind, lang: &str, title: &str, selected| Track {
        id: TrackId::new(id).unwrap(),
        kind,
        lang: Some(lang.into()),
        title: Some(title.into()),
        default: false,
        forced: false,
        external: false,
        selected,
    };
    now.snapshot.tracks = TrackList {
        tracks: vec![
            track(
                1,
                TrackKind::Audio,
                "ja-JP",
                "Japanese 2.0 Stereo Original",
                true,
            ),
            track(
                2,
                TrackKind::Audio,
                "en-US",
                "English 5.1 Surround Dub",
                false,
            ),
            track(
                1,
                TrackKind::Sub,
                "en-US",
                "English (Full Subtitle) [Example Subs]",
                true,
            ),
            track(
                2,
                TrackKind::Sub,
                "en-US",
                "English (Signs and Songs) [Example Subs]",
                false,
            ),
        ],
        truncated: false,
    };
    report(&services, Event::NowPlaying(Arc::new(now)), cx);
    let ids = [
        "now-playing-title",
        "now-playing-play",
        "now-playing-change",
        "now-playing-keep",
        "now-playing-audio",
        "now-playing-subtitles",
        "now-playing-small",
        "now-playing-stop",
    ];
    let drawn: Vec<_> = ids.iter().map(|id| (*id, bounds(cx, id))).collect();
    let bar = bounds(cx, "now-playing");
    for (i, (a, ab)) in drawn.iter().enumerate() {
        assert!(within(*ab, bar), "{width}: {a} {ab:?} out of {bar:?}");
        for (b, bb) in &drawn[i + 1..] {
            assert!(
                !ab.intersects(bb),
                "{width}: {a} {ab:?} overlaps {b} {bb:?}"
            );
        }
    }
    let title = bounds(cx, "now-playing-title");
    assert!(
        title.size.width >= px(150.0),
        "{width}: the title has {title:?}"
    );
}

#[gpui::test]
fn long_tracks_overlap_nothing_at_1000(cx: &mut TestAppContext) {
    long_tracks_overlap_nothing_at(1000.0, cx);
}

#[gpui::test]
fn long_tracks_overlap_nothing_at_1440(cx: &mut TestAppContext) {
    long_tracks_overlap_nothing_at(1440.0, cx);
}

#[gpui::test]
fn long_tracks_overlap_nothing_at_2560(cx: &mut TestAppContext) {
    long_tracks_overlap_nothing_at(2560.0, cx);
}

#[gpui::test]
fn long_tracks_overlap_nothing_at_360(cx: &mut TestAppContext) {
    long_tracks_overlap_nothing_at(360.0, cx);
}

/// What [`library_shell`] holds: a work on disk linked to entry 1, and
/// a stream started outside any release list.
struct Library {
    services: Entity<Services>,
    _dir: tempfile::TempDir,
    store: storage::Store,
    work: domain::ids::WorkId,
    /// Episode 2 of the work on disk.
    chapter: domain::ids::ChapterId,
    /// A cached download picked for entry 1, holding episode 4 as its
    /// file 0.
    download: DownloadId,
}

/// A cached download picked for entry 1 on `key`, holding episode 4 as
/// its file 0 with its subtitles, as a stream started outside any release list leaves.
fn cached_episode_four(
    store: &storage::Store,
    key: &domain::tracker::TrackerKey,
    at: domain::time::Timestamp,
) -> DownloadId {
    use domain::download::{
        AnimeFile, DownloadPurpose, DownloadSource, DownloadTarget, FileRole, InfoHash,
        NewDownload, NewFile,
    };
    use domain::episode::{EpisodeNumber, EpisodeRange};
    let new = NewDownload {
        info_hash: InfoHash::from_bytes(&[4; 20]).unwrap(),
        kind: domain::library::MediaKind::Anime,
        name: "Example Anime - 04".into(),
        source: DownloadSource::Magnet("magnet:?xt=urn:btih:example".into()),
        feed: None,
        release_title: "Example Anime - 04".into(),
        target: Some(DownloadTarget {
            tracker: key.clone(),
            remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(1)),
        }),
        work: None,
        work_title: Some("Example Anime".into()),
        added_at: at,
        purpose: DownloadPurpose::Cache,
    };
    let video = NewFile {
        index: 0,
        rel_path: "Example Anime - 04.mkv".into(),
        size: 100,
        selected: true,
        volumes: None,
        anime: Some(AnimeFile {
            role: FileRole::Video,
            companion_of: None,
            season: None,
            episodes: Some(EpisodeRange::single(EpisodeNumber::whole(4).unwrap())),
        }),
    };
    // Its subtitles, which are no video of their own.
    let subtitles = NewFile {
        index: 1,
        rel_path: "Example Anime - 04.en.ass".into(),
        anime: Some(AnimeFile {
            role: FileRole::Subtitle,
            companion_of: Some(0),
            season: None,
            episodes: None,
        }),
        ..video.clone()
    };
    store.download_add(&new, vec![video, subtitles]).unwrap().id
}

/// "Example Anime" scanned from `dir` with episodes 1 and 2: the work,
/// and the chapter of episode 2.
fn example_anime_on_disk(
    store: &storage::Store,
    dir: &std::path::Path,
    at: domain::time::Timestamp,
) -> (domain::ids::WorkId, domain::ids::ChapterId) {
    let anime = dir.join("Anime");
    std::fs::create_dir_all(anime.join("Example Anime")).unwrap();
    for n in ["01", "02"] {
        std::fs::write(
            anime.join(format!("Example Anime/Example Anime - {n}.mkv")),
            crate::services::scan::video::tests::mkv(),
        )
        .unwrap();
    }
    store
        .upsert_library(
            crate::services::scan::scan(&anime, &crate::services::scan::KnownFiles::new()).unwrap(),
            at,
        )
        .unwrap();
    let work = store.works(None).unwrap()[0].id;
    let chapter = store
        .chapters(work)
        .unwrap()
        .into_iter()
        .find(|c| c.number.map(domain::library::Number::floor) == Some(2))
        .unwrap()
        .id;
    (work, chapter)
}

/// The shell at `width` over a library database: "Example Anime" on
/// disk with episodes 1 and 2, linked to the listed entry 1, and a
/// cached stream of its episode 4, as one started from an episode row,
/// the Downloads screen or before a restart.
fn library_shell(width: f32, cx: &mut TestAppContext) -> (Library, &mut VisualTestContext) {
    library_shell_with(width, None, cx)
}

/// [`library_shell`] with `feeds` for one-click Play.
fn library_shell_with<'a>(
    width: f32,
    feeds: Option<&crate::feeds::find::tests::Feeds>,
    cx: &'a mut TestAppContext,
) -> (Library, &'a mut VisualTestContext) {
    init(cx);
    if let Some(feeds) = feeds {
        cx.update(|cx| cx.set_global(feeds.service.clone()));
    }
    let dir = tempfile::tempdir().unwrap();
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let at = domain::time::Timestamp::from_millis(1_800_000_000_000);
    let (work, chapter) = example_anime_on_disk(&store, dir.path(), at);
    let key = domain::tracker::TrackerKey::new("example-tracker").unwrap();
    let entry = crate::services::convert::to_domain_remote(tracker::RemoteId(1));
    store
        .set_link(domain::tracker::TrackerLink {
            work,
            tracker: key.clone(),
            remote_id: entry,
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
    let download = cached_episode_four(&store, &key, at);
    let config = crate::services::Config {
        store: Some(store.clone()),
        tracker: None,
        tokens: Box::new(crate::services::session::Fixed(None)),
        folders: Vec::new(),
        backup_dir: dir.path().join("backups"),
        debounce: Duration::ZERO,
    };
    let services = cx.new(|cx| Services::start_inline(config, cx).0);
    cx.run_until_parked();
    let player = Arc::new(FakePlayer::new());
    let playback = Arc::new(Playback::new(
        player,
        store.clone(),
        Arc::new(StoreSink(store.clone())),
        Arc::new(move || at),
    ));
    let mut listed = tracker::fake::entry(
        tracker::MediaKind::Anime,
        1,
        "Example Anime",
        tracker::ListStatus::Current,
        1,
    );
    listed.media.episodes = Some(12);
    let sequel = tracker::fake::entry(
        tracker::MediaKind::Anime,
        2,
        "Example Anime Second Season",
        tracker::ListStatus::Planning,
        0,
    );
    let local = crate::services::model::load_local(&store, Some(&key)).unwrap();
    services.update(cx, |s, cx| {
        s.apply(
            Event::Player(PlayerState::Ready {
                version: player::process::MIN_VERSION,
                path: std::path::PathBuf::from("/opt/player/bin/mpv"),
                playback,
            }),
            cx,
        );
        s.apply(
            Event::Remote(Arc::new(crate::services::model::RemoteSnapshot {
                entries: vec![listed, sequel],
                ..Default::default()
            })),
            cx,
        );
        s.apply(Event::Local(Arc::new(local)), cx);
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let held = services.clone();
    let (_root, vcx) = cx.add_window_view(|window, cx| AppRoot::new(images, held, window, cx));
    vcx.simulate_resize(gsize(px(width), px(800.0)));
    vcx.run_until_parked();
    let lib = Library {
        services,
        _dir: dir,
        store,
        work,
        chapter,
        download,
    };
    (lib, vcx)
}

/// `episode` plays, loaded.
fn plays(episode: Episode) -> Event {
    with(move |n| {
        n.episode = Some(episode);
        n.next = None;
    })
}

/// The release list Change opened, as it was asked for.
fn change_opened(cx: &mut VisualTestContext) -> crate::ui::find_episodes::OpenFindEpisodes {
    click(cx, "now-playing-change");
    cx.update(|window, cx| {
        let root = window.root::<AppRoot>().flatten().expect("the root");
        let r = root.read(cx);
        let panel = r.find_episodes().expect("Change opened the release list");
        panel.read(cx).request().clone()
    })
}

/// Change on a library episode: its work's entry, that episode, by
/// hand.
#[gpui::test]
fn a_library_episode_offers_change_for_its_episode(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    report(&lib.services, plays(Episode::Chapter(lib.chapter)), cx);
    let open = change_opened(cx);
    assert_eq!(open.episode, domain::episode::EpisodeNumber::whole(2));
    assert_eq!(open.local, Some(lib.work));
    assert_eq!(
        open.remote.map(|k| k.id),
        Some(tracker::RemoteId(1)),
        "{open:?}"
    );
    assert_eq!(open.title, "Example Anime");
    assert!(open.auto.is_none() && open.unsure.is_none(), "by hand");
}

/// Change on a stream not picked from a list in this session (an
/// episode row, one-click, the Downloads screen, before a restart): the
/// entry and episode its download recorded.
#[gpui::test]
fn a_stream_not_picked_from_a_list_offers_change_for_its_episode(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    let streamed = Episode::Streamed {
        download: lib.download,
        file: 0,
    };
    report(&lib.services, plays(streamed), cx);
    let open = change_opened(cx);
    assert_eq!(open.episode, domain::episode::EpisodeNumber::whole(4));
    assert_eq!(open.remote.map(|k| k.id), Some(tracker::RemoteId(1)));
    assert!(open.auto.is_none() && open.unsure.is_none(), "by hand");
}

/// What Change cannot place gets none: a file the download does not
/// have, a chapter the library does not know.
#[gpui::test]
fn change_needs_the_work_and_the_episode(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    let unknown = Episode::Streamed {
        download: lib.download,
        file: 9,
    };
    report(&lib.services, plays(unknown), cx);
    assert!(cx.debug_bounds("now-playing").is_some());
    assert!(cx.debug_bounds("now-playing-change").is_none(), "no file 9");
    let gone = Episode::Chapter(domain::ids::ChapterId::from_raw(999));
    report(&lib.services, plays(gone), cx);
    assert!(
        cx.debug_bounds("now-playing-change").is_none(),
        "no chapter"
    );
}

/// The bar with Change for a library episode fits at `width`.
fn library_change_fits_at(width: f32, cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(width, cx);
    report(&lib.services, plays(Episode::Chapter(lib.chapter)), cx);
    let bar = bounds(cx, "now-playing");
    let ids = [
        "now-playing-title",
        "now-playing-change",
        "now-playing-stop",
    ];
    for id in ids {
        let b = bounds(cx, id);
        assert!(within(b, bar), "{width}: {id} {b:?} out of {bar:?}");
    }
    let (title, change) = (bounds(cx, ids[0]), bounds(cx, ids[1]));
    assert!(!title.intersects(&change), "{width}: {title:?} {change:?}");
}

#[gpui::test]
fn library_change_fits_at_360(cx: &mut TestAppContext) {
    library_change_fits_at(360.0, cx);
}

#[gpui::test]
fn library_change_fits_at_2560(cx: &mut TestAppContext) {
    library_change_fits_at(2560.0, cx);
}

/// While the stream loads, Change knows its episode from the download's
/// only video: its subtitles are no second one.
#[gpui::test]
fn a_loading_stream_offers_change_for_its_only_video(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    let loading = Event::NowPlaying(Arc::new(NowPlaying {
        loading: Some(Loading {
            download: lib.download,
            title: "Example Anime – 4".into(),
            status: None,
            release: None,
        }),
        ..NowPlaying::default()
    }));
    report(&lib.services, loading, cx);
    let open = change_opened(cx);
    assert_eq!(open.episode, domain::episode::EpisodeNumber::whole(4));
}

/// A video the download recorded as another entry's episode opens that
/// entry's list.
#[gpui::test]
fn change_follows_the_entry_recorded_for_the_video(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    let sequel = crate::services::convert::to_domain_remote(tracker::RemoteId(2));
    lib.store
        .download_set_entries(lib.download, &[(0, sequel)])
        .unwrap();
    let streamed = Episode::Streamed {
        download: lib.download,
        file: 0,
    };
    report(&lib.services, plays(streamed), cx);
    let open = change_opened(cx);
    assert_eq!(open.remote.map(|k| k.id), Some(tracker::RemoteId(2)));
    assert_eq!(open.title, "Example Anime Second Season");
}

// Video in the window: Linux only (`crate::in_window`).
#[cfg(target_os = "linux")]
#[path = "tests/video.rs"]
mod video;

#[path = "tests/next.rs"]
mod next_tests;
