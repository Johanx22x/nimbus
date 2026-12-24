// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The next episode (ADR 0038): the card in the credits and at the end,
//! its countdown, the bar's Next, Shift+N, one-click Play asked ahead,
//! and the play button following mpv's state. Fictional names only.

use super::*;

#[cfg(target_os = "linux")]
use crate::in_window::TestSurface;

/// What plays, as [`with`], `left` seconds before the end of the
/// 1432 s episode.
fn before_the_end(left: f64, edit: impl FnOnce(&mut NowPlaying)) -> Event {
    with(move |n| {
        n.snapshot.position = MediaTime::from_secs(1432.0 - left);
        edit(n);
    })
}

/// The card shows in the credits, over the bar and centred with it,
/// never wider than its cap: from a narrow window to a wide one.
fn the_card_fits_at(width: f32, cx: &mut TestAppContext) {
    let (services, _player, _dir, cx) = shell(width, cx);
    report(&services, playing(true), cx);
    assert!(
        cx.debug_bounds("now-playing-next-card").is_none(),
        "{width}: not before the credits"
    );
    report(&services, before_the_end(60.0, |_| {}), cx);
    let card = bounds(cx, "now-playing-next-card");
    let bar = bounds(cx, "now-playing");
    assert!(
        card.bottom() <= bar.top() + px(0.5),
        "{width}: over the bar"
    );
    assert!(card.size.width <= px(next::CARD_MAX) + px(0.5), "{width}");
    assert!(
        (card.center().x - bar.center().x).abs() < px(1.0),
        "{width}: centred"
    );
    let window = cx.update(|window, _| window.viewport_size());
    assert!(
        card.left() >= px(0.0) && card.right() <= window.width,
        "{width}"
    );
    for id in ["now-playing-next-cancel", "now-playing-next-now"] {
        assert!(within(bounds(cx, id), card), "{width}: {id}");
    }
    assert_eq!(next_in(&services, cx), Some(10));
}

#[gpui::test]
fn the_card_fits_at_360(cx: &mut TestAppContext) {
    the_card_fits_at(360.0, cx);
}

#[gpui::test]
fn the_card_fits_at_1440(cx: &mut TestAppContext) {
    the_card_fits_at(1440.0, cx);
}

#[gpui::test]
fn the_card_fits_at_2560(cx: &mut TestAppContext) {
    the_card_fits_at(2560.0, cx);
}

/// Paused in the credits, the countdown waits; playing on, it runs.
#[gpui::test]
fn the_countdown_waits_while_paused_in_the_credits(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(
        &services,
        before_the_end(60.0, |n| n.snapshot.paused = true),
        cx,
    );
    assert_eq!(next_in(&services, cx), Some(10));
    cx.executor().advance_clock(Duration::from_secs(15));
    cx.run_until_parked();
    assert_eq!(next_in(&services, cx), Some(10), "waits");
    assert_eq!(opens(&player), 0);
    report(&services, before_the_end(60.0, |_| {}), cx);
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert_eq!(next_in(&services, cx), Some(7), "runs again");
}

/// Without "Play the next episode" the card shows with no countdown,
/// and nothing plays on its own.
#[gpui::test]
fn without_autoplay_the_card_has_no_countdown(cx: &mut TestAppContext) {
    let (services, player, _dir, cx) = shell(1440.0, cx);
    report(&services, before_the_end(30.0, |n| n.auto_next = false), cx);
    assert!(cx.debug_bounds("now-playing-next-card").is_some());
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    assert_eq!(opens(&player), 0);
}

/// Shift+N over the video plays the next episode at once, wherever the
/// episode is.
// Shift+N is a key of the video in the window: Linux only.
#[cfg(target_os = "linux")]
#[gpui::test]
fn shift_n_plays_the_next_episode(cx: &mut TestAppContext) {
    let surface = ::video::VideoSurface::without_wayland();
    let _session = surface.sink();
    cx.update(|cx| cx.set_global(TestSurface(surface)));
    let (services, player, dir, cx) = shell(1440.0, cx);
    let playback = playback(&services, cx);
    let [one, two] = episodes(&dir)[..] else {
        panic!("two episodes")
    };
    player.script(FakeMedia::lasting(1440.0));
    playback.play_chapter(one, "Example Anime – 1").unwrap();
    report(
        &services,
        Event::NowPlaying(Arc::new(playback.current())),
        cx,
    );
    assert!(cx.debug_bounds("now-playing-next").is_some(), "the button");
    player.script(FakeMedia::lasting(1440.0));
    cx.simulate_keystrokes("shift-n");
    cx.run_until_parked();
    assert_eq!(opens(&player), 2);
    assert_eq!(playback.playing(), Some(Episode::Chapter(two)));
}

/// The play button says what mpv does: paused, playing, or waiting for
/// data with a spinner; across a load, a pause and a resume.
#[gpui::test]
fn the_play_button_follows_mpv(cx: &mut TestAppContext) {
    let (services, player, dir, cx) = shell(1440.0, cx);
    let playback = playback(&services, cx);
    let shown = |cx: &mut VisualTestContext| {
        ["play", "pause", "buffering"]
            .into_iter()
            .filter(|s| match *s {
                "play" => cx.debug_bounds("now-playing-shows-play").is_some(),
                "pause" => cx.debug_bounds("now-playing-shows-pause").is_some(),
                _ => cx.debug_bounds("now-playing-shows-buffering").is_some(),
            })
            .collect::<Vec<_>>()
    };
    let now = |cx: &mut VisualTestContext| {
        report(
            &services,
            Event::NowPlaying(Arc::new(playback.current())),
            cx,
        );
    };
    let first = episodes(&dir)[0];
    player.script(FakeMedia::lasting(1440.0));
    playback.play_chapter(first, "Example Anime – 1").unwrap();
    now(cx);
    assert_eq!(shown(cx), ["pause"], "a new load plays");
    playback.send(Control::Pause);
    now(cx);
    assert_eq!(shown(cx), ["play"]);
    playback.send(Control::Play);
    now(cx);
    assert_eq!(shown(cx), ["pause"]);
    report(&services, with(|n| n.snapshot.buffering = true), cx);
    assert_eq!(shown(cx), ["buffering"]);
    assert!(cx.debug_bounds("now-playing-buffering").is_none());
    assert!(
        cx.debug_bounds("now-playing-play").is_some(),
        "still pauses"
    );
    report(
        &services,
        with(|n| {
            n.snapshot.buffering = true;
            n.snapshot.paused = true;
        }),
        cx,
    );
    assert_eq!(shown(cx), ["play"], "paused while it waits");
}

/// The stream of episode 4 of the library shell's entry, in its credits,
/// with episode 5 one-click Play's to pick.
fn stream_in_the_credits(lib: &Library, number: u32) -> Event {
    let download = lib.download;
    before_the_end(30.0, move |n| {
        n.episode = Some(Episode::Streamed { download, file: 0 });
        n.next = Some(NextEpisode {
            number: domain::library::Number::whole(number),
            title: None,
            source: NextSource::Find,
        });
    })
}

/// For an episode one-click Play picks, the card asks it ahead; with no
/// release it is sure of, the card says so, runs no countdown, and its
/// Find episodes opens the list for that episode, saying why.
#[gpui::test]
fn with_no_sure_release_the_card_says_so_and_opens_find_episodes(cx: &mut TestAppContext) {
    use crate::feeds::{
        FeedMedia,
        find::tests::{Feeds, PLAIN},
    };
    let feeds = Feeds::new();
    let (_, a) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    // No season chain here: the match is only likely, never sure.
    a.put([sources::fake::release(
        "x",
        "[Example Subs] Example Anime - 05 [1080p][Sub EN]",
        30,
    )]);
    let (lib, cx) = library_shell_with(1440.0, Some(&feeds), cx);
    report(&lib.services, stream_in_the_credits(&lib, 5), cx);
    assert!(cx.debug_bounds("now-playing-next-card").is_some());
    let root = cx.update(|window, _| window.root::<AppRoot>().flatten().unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while cx.debug_bounds("now-playing-next-find").is_none() {
        assert!(std::time::Instant::now() < deadline, "never settled");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }
    assert!(cx.debug_bounds("find-backdrop").is_none(), "asked unseen");
    assert!(cx.debug_bounds("now-playing-next-left").is_none());
    let line = cx.update(|_, cx| {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("number", "5");
        cx.t_args("now-playing-next-no-release", &args)
    });
    assert!(line.contains('5'), "{line}");
    click(cx, "now-playing-next-find");
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let asked = root.read_with(cx, |r, cx| {
        r.find_episodes().map(|p| {
            let p = p.read(cx);
            (p.request().episode, p.request().unsure.is_some())
        })
    });
    assert_eq!(
        asked,
        Some((domain::episode::EpisodeNumber::whole(5), true))
    );
    assert!(cx.debug_bounds("find-backdrop").is_some(), "shown by hand");
}

/// Past the entry's known count there is no next episode to pick: no
/// card, no Next.
#[gpui::test]
fn past_the_count_there_is_no_next_episode(cx: &mut TestAppContext) {
    let (lib, cx) = library_shell(1440.0, cx);
    report(&lib.services, stream_in_the_credits(&lib, 13), cx);
    assert!(cx.debug_bounds("now-playing").is_some());
    assert!(cx.debug_bounds("now-playing-next").is_none());
    assert!(cx.debug_bounds("now-playing-next-card").is_none());
    report(&lib.services, stream_in_the_credits(&lib, 5), cx);
    assert!(cx.debug_bounds("now-playing-next").is_some(), "5 of 12");
}
