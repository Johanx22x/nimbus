// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime rows of the Downloads screen (M3 plan, flow G10), on rows made
//! here. Fictional names only.

use domain::download::DownloadPurpose;
use domain::episode::{EpisodeNumber, PlaybackPosition, Watched};
use domain::library::CompanionRole;
use domain::playback::EpisodeProgress;

use super::*;
use crate::services::playback::NowPlaying;

fn ep(n: u32) -> EpisodeRange {
    EpisodeRange::single(EpisodeNumber::whole(n).unwrap())
}

fn progress(watched: bool, at_ms: u64) -> EpisodeProgress {
    EpisodeProgress {
        position: Some(PlaybackPosition::from_millis(at_ms, 1_440_000).unwrap()),
        played_ms: None,
        watched: watched.then_some(Watched {
            at: Timestamp::from_millis(1),
        }),
        updated_at: Timestamp::from_millis(2),
    }
}

fn video(file: u32, n: u32, progress: Option<EpisodeProgress>) -> EpisodeFile {
    EpisodeFile {
        file,
        episodes: Some(ep(n)),
        season: None,
        companions: Vec::new(),
        progress,
        chapter: None,
    }
}

/// An anime download in `state`, cached or not.
fn anime(raw: i64, state: DownloadState, cache: bool) -> DownloadRow {
    let mut r = row(raw, state);
    r.download.kind = MediaKind::Anime;
    r.download.work_title = Some("Example Anime".into());
    r.download.release_title = format!("Example Anime - {raw:02}");
    if cache {
        r.download.purpose = DownloadPurpose::Cache;
    }
    r
}

/// A screen over `rows`, each anime one with its episodes.
fn screen(
    rows: Vec<DownloadRow>,
    episodes: Vec<(i64, Vec<EpisodeFile>)>,
    width: f32,
    cx: &mut TestAppContext,
) -> Screen<'_> {
    let control = Counting::of_rows(rows, None);
    *control.episodes.lock().unwrap() = episodes
        .into_iter()
        .map(|(raw, files)| (DownloadId::from_raw(raw), Episodes { files }))
        .collect();
    open(control, width, cx)
}

fn id(raw: i64) -> DownloadId {
    DownloadId::from_raw(raw)
}

fn played(s: &mut Screen<'_>) -> Option<PlayRequest> {
    s.view.read_with(s.cx, |v, _| v.played().cloned())
}

#[gpui::test]
fn an_anime_row_names_its_episodes_and_its_cache(cx: &mut TestAppContext) {
    let rows = vec![
        anime(1, DownloadState::Seeding, true),
        anime(2, DownloadState::Downloading, false),
        anime(3, DownloadState::Paused, true),
        anime(4, DownloadState::Seeding, true),
        row(5, DownloadState::Done),
    ];
    let batch = (5..=12).map(|n| video(n - 5, n, None)).collect();
    let mut s = screen(
        rows,
        vec![
            (1, vec![video(0, 7, None)]),
            (2, batch),
            (3, vec![video(0, 5, Some(progress(false, 495_000)))]),
            (4, vec![video(0, 6, Some(progress(true, 1_440_000)))]),
        ],
        1440.0,
        cx,
    );
    let one = s.item(id(1));
    assert!(one.cache);
    assert_eq!(one.acts(), [Act::Play, Act::Keep, Act::Remove]);
    let title = |s: &mut Screen<'_>, raw| {
        let item = s.item(id(raw));
        s.cx.update(|_, cx| coverage_text(item.episodes.coverage().unwrap(), cx))
    };
    assert_eq!(title(&mut s, 1).as_ref(), "Episode 7");
    assert_eq!(title(&mut s, 2).as_ref(), "Episodes 5–12");
    let batch = s.item(id(2));
    assert!(!batch.cache);
    assert_eq!(batch.acts(), [Act::Play, Act::Pause, Act::Remove]);
    assert_eq!(s.item(id(3)).acts(), [Act::Play, Act::Keep, Act::Remove]);
    for raw in 1..=5 {
        assert!(s.drawn(sel("kind", id(raw))).is_some(), "kind badge {raw}");
    }
    for raw in [1, 3, 4] {
        assert!(s.drawn(sel("cache", id(raw))).is_some(), "cache tag {raw}");
    }
    assert!(s.drawn(sel("cache", id(2))).is_none());
    assert!(s.drawn(sel("cache", id(5))).is_none());
    assert!(s.drawn(sel("watching", id(3))).is_some());
    assert!(s.drawn(sel("watched", id(4))).is_some());
    assert!(s.drawn(sel("watched", id(1))).is_none());
    assert!(s.drawn(sel("watching", id(1))).is_none());
    let tags = |s: &mut Screen<'_>, raw| {
        let item = s.item(id(raw));
        s.cx.update(|_, cx| {
            cache_tags(&item, cx)
                .into_iter()
                .map(|(_, t, _)| t.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(tags(&mut s, 3), ["Cache", "Watching · 08:15"]);
    assert_eq!(tags(&mut s, 4), ["Cache", "Watched"]);
    assert_eq!(tags(&mut s, 2), [] as [String; 0]);
    // Manga rows keep M2's buttons.
    assert_eq!(s.item(id(5)).acts(), [Act::OpenFolder, Act::Remove]);
    assert!(s.drawn(sel("play", id(1))).is_some());
    assert!(s.drawn(sel("keep", id(1))).is_some());
    assert!(s.drawn(sel("play", id(5))).is_none());
}

#[gpui::test]
fn the_cache_filter_shows_cached_rows_only_when_there_are_some(cx: &mut TestAppContext) {
    let rows = vec![
        anime(1, DownloadState::Seeding, true),
        anime(2, DownloadState::Seeding, false),
        anime(3, DownloadState::Paused, true),
    ];
    let mut s = screen(rows, Vec::new(), 1280.0, cx);
    s.click("downloads-filter-cache");
    let shown: Vec<i64> = s
        .view
        .read_with(s.cx, |v, _| v.shown().iter().map(|i| i.id.raw()).collect());
    assert_eq!(shown, [3, 1], "grouped by state: active before seeding");
    let label = s.cx.update(|_, cx| {
        let mut args = FluentArgs::new();
        args.set("count", 2);
        cx.t_args("downloads-filter-cache", &args)
    });
    assert_eq!(label.as_ref(), "Cache 2");
    // Its last row goes: so do its segment and the filter.
    *s.control.rows.lock().unwrap() = vec![anime(2, DownloadState::Seeding, false)];
    s.changed();
    assert!(s.drawn("downloads-filter-cache").is_none());
    assert_eq!(s.view.read_with(s.cx, |v, _| v.shown().len()), 1);
}

#[gpui::test]
fn a_row_streaming_says_so_and_offers_no_play(cx: &mut TestAppContext) {
    let rows = vec![
        anime(1, DownloadState::Downloading, true),
        anime(2, DownloadState::Seeding, true),
    ];
    let mut s = screen(
        rows,
        vec![(1, vec![video(0, 7, None)]), (2, vec![video(0, 6, None)])],
        1280.0,
        cx,
    );
    assert!(!s.item(id(1)).streaming);
    assert!(s.drawn(sel("play", id(1))).is_some());
    s.services.update(s.cx, |services, _| {
        services.set_now_playing(Some(NowPlaying {
            episode: Some(Episode::Streamed {
                download: id(1),
                file: 0,
            }),
            ..NowPlaying::default()
        }));
    });
    s.changed();
    let item = s.item(id(1));
    assert!(item.streaming);
    assert_eq!(item_label(&item), "downloads-state-streaming");
    assert_eq!(item.group, Group::Active, "grouped by its state still");
    assert_eq!(item.acts(), [Act::Keep, Act::Remove]);
    assert!(s.drawn(sel("play", id(1))).is_none());
    assert!(s.drawn(sel("keep", id(1))).is_some());
    let other = s.item(id(2));
    assert!(!other.streaming, "only the download that plays");
    assert_eq!(item_label(&other), "downloads-state-seeding");
    // It stops: Play comes back.
    s.services.update(s.cx, |services, _| {
        services.set_now_playing(Some(NowPlaying {
            episode: None,
            ..NowPlaying::default()
        }));
    });
    s.changed();
    assert!(s.drawn(sel("play", id(1))).is_some());
}

#[gpui::test]
fn a_row_being_kept_says_moving_and_offers_nothing(cx: &mut TestAppContext) {
    let mut moving = anime(1, DownloadState::Seeding, true);
    moving.moving = true;
    let mut s = screen(vec![moving], vec![(1, vec![video(0, 7, None)])], 1280.0, cx);
    let item = s.item(id(1));
    assert_eq!(item_label(&item), "downloads-state-moving");
    assert_eq!(item.acts(), []);
    assert_eq!(item.to_play(), None);
    assert!(s.drawn(sel("remove", id(1))).is_none());
    assert!(s.drawn(sel("state", id(1))).is_some());
    let words = s.cx.update(|_, cx| cx.t("downloads-state-moving"));
    assert_eq!(words.as_ref(), "Moving to library");
}

#[gpui::test]
fn play_streams_the_episode_with_its_companions(cx: &mut TestAppContext) {
    let mut one = video(0, 7, Some(progress(false, 60_000)));
    one.companions = vec![StreamedCompanion {
        file: 1,
        role: CompanionRole::Subtitle,
        language: Some("en".into()),
        label: None,
    }];
    let mut s = screen(
        vec![anime(1, DownloadState::Paused, true)],
        vec![(1, vec![one.clone()])],
        1280.0,
        cx,
    );
    s.click(sel("play", id(1)));
    assert_eq!(
        played(&mut s),
        Some(PlayRequest::Stream {
            download: id(1),
            file: 0,
            companions: one.companions,
            title: "Example Anime · Episode 7".into(),
        })
    );
    assert!(s.calls().is_empty(), "the download service is not called");
}

#[gpui::test]
fn play_on_a_batch_starts_the_next_episode_not_watched(cx: &mut TestAppContext) {
    let files = vec![
        video(3, 1, Some(progress(true, 1_440_000))),
        video(4, 2, Some(progress(true, 1_440_000))),
        video(5, 3, Some(progress(false, 10_000))),
        video(6, 4, None),
    ];
    let mut s = screen(
        vec![anime(1, DownloadState::Downloading, false)],
        vec![(1, files)],
        1280.0,
        cx,
    );
    s.click(sel("play", id(1)));
    match played(&mut s) {
        Some(PlayRequest::Stream { file, title, .. }) => {
            assert_eq!(file, 5);
            assert_eq!(title, "Example Anime · Episode 3");
        }
        other => panic!("{other:?}"),
    }
}

#[gpui::test]
fn a_download_in_the_library_plays_its_chapter(cx: &mut TestAppContext) {
    let mut placed = video(0, 2, None);
    placed.chapter = Some(ChapterId::from_raw(42));
    let mut seeding = anime(1, DownloadState::Seeding, false);
    seeding.download.library_root = Some(PathBuf::from("/srv/example/Anime"));
    let done = anime(2, DownloadState::Done, false);
    let mut s = screen(
        vec![seeding, done],
        vec![(1, vec![placed]), (2, vec![video(0, 3, None)])],
        1280.0,
        cx,
    );
    assert_eq!(
        s.item(id(1)).acts(),
        [Act::Play, Act::StopSeeding, Act::OpenFolder, Act::Remove]
    );
    s.click(sel("play", id(1)));
    assert_eq!(
        played(&mut s),
        Some(PlayRequest::Chapter {
            chapter: ChapterId::from_raw(42),
            title: "Example Anime · Episode 2".into(),
        })
    );
    // Done, the engine's copy is gone: with no chapter, nothing plays.
    assert_eq!(s.item(id(2)).acts(), [Act::OpenFolder, Act::Remove]);
    assert!(s.drawn(sel("play", id(2))).is_none());
}

#[gpui::test]
fn failed_or_conflicted_rows_offer_no_play(cx: &mut TestAppContext) {
    let mut failed = anime(1, DownloadState::Failed, true);
    failed.download.error = Some("example".into());
    let mut conflict = anime(2, DownloadState::Seeding, false);
    conflict.download.link_conflict = true;
    let mut s = screen(
        vec![failed, conflict],
        vec![(1, vec![video(0, 1, None)]), (2, vec![video(0, 2, None)])],
        1280.0,
        cx,
    );
    assert_eq!(s.item(id(1)).acts(), [Act::Remove]);
    assert_eq!(
        s.item(id(2)).acts(),
        [
            Act::OpenWork,
            Act::KeepLink,
            Act::LinkPicked,
            Act::Unlink,
            Act::Remove
        ]
    );
}

#[gpui::test]
fn keep_asks_the_service_once(cx: &mut TestAppContext) {
    let s = screen(
        vec![anime(1, DownloadState::Seeding, true)],
        vec![(1, vec![video(0, 7, None)])],
        1280.0,
        cx,
    );
    let view = s.view.clone();
    s.cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.act(id(1), Act::Keep, window, cx);
            v.act(id(1), Act::Keep, window, cx);
        });
    });
    s.cx.run_until_parked();
    assert_eq!(s.calls(), [format!("keep {}", id(1))]);
    assert!(s.view.read_with(s.cx, |v, _| v.error().is_none()));
}

#[gpui::test]
fn keep_on_the_real_service_leaves_a_download_as_it_is(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    // A manga download is no cached one: Keep is not offered, and asked
    // anyway the service leaves it.
    assert!(!s.item(st.seeding).acts().contains(&Act::Keep));
    let view = s.view.clone();
    let seeding = st.seeding;
    s.cx.update(|window, cx| view.update(cx, |v, cx| v.act(seeding, Act::Keep, window, cx)));
    s.cx.run_until_parked();
    assert_eq!(s.item(st.seeding).state, DownloadState::Seeding);
    assert!(s.view.read_with(s.cx, |v, _| v.error().is_none()));
    assert!(s.item(st.seeding).episodes.files.is_empty(), "manga");
}

/// Wide and narrow, an anime row's badges and buttons stay inside it.
fn fits(width: f32, cx: &mut TestAppContext) {
    let mut paused = anime(1, DownloadState::Paused, true);
    paused.download.work_title = Some("Example Anime With A Rather Long Title".into());
    let mut s = screen(
        vec![paused, anime(2, DownloadState::Downloading, false)],
        vec![
            (1, vec![video(0, 5, Some(progress(false, 495_000)))]),
            (2, (1..=12).map(|n| video(n, n, None)).collect()),
        ],
        width,
        cx,
    );
    let list = s.bounds("downloads-list");
    if width > 1180.0 {
        assert_eq!(list.size.width, LIST_MAX);
        let left = list.left();
        let right = px(width) - list.right();
        assert!((left - right).abs() < px(1.0), "{left:?} {right:?}");
    }
    for raw in [1, 2] {
        let row = s.bounds(sel("row", id(raw)));
        for what in ["kind", "state", "play", "remove"] {
            let b = s.bounds(sel(what, id(raw)));
            assert!(b.right() <= row.right() + px(1.0), "{what} of {raw}");
            assert!(b.bottom() <= row.bottom(), "{what} of {raw} inside");
        }
    }
    let watching = s.bounds(sel("watching", id(1)));
    assert!(watching.right() <= list.right() + px(1.0));
}

#[gpui::test]
fn anime_rows_fit_at_360_px(cx: &mut TestAppContext) {
    fits(360.0, cx);
}

#[gpui::test]
fn anime_rows_fit_at_2560_px(cx: &mut TestAppContext) {
    fits(2560.0, cx);
}

#[gpui::test]
fn the_new_words_are_in_spanish_too(cx: &mut TestAppContext) {
    let s = screen(Vec::new(), Vec::new(), 1280.0, cx);
    s.cx.update(|_, cx| cx.set_global(I18n::new("es")));
    let words = s.cx.update(|_, cx| {
        [
            coverage_text(ep(7), cx).to_string(),
            cx.t("downloads-state-streaming").to_string(),
            cx.t("downloads-play").to_string(),
            cx.t("downloads-keep").to_string(),
        ]
    });
    assert_eq!(
        words,
        ["Episodio 7", "Reproduciendo", "Reproducir", "Conservar"]
    );
}

#[test]
fn times_read_as_a_clock() {
    assert_eq!(clock_text(0), "00:00");
    assert_eq!(clock_text(495_999), "08:15");
    assert_eq!(clock_text(3_723_000), "1:02:03");
    assert_eq!(clock_text(3_600_000), "1:00:00");
}

#[gpui::test]
fn the_done_filter_and_m2_segments_show_even_when_empty(cx: &mut TestAppContext) {
    let rows = vec![
        row(1, DownloadState::Done),
        row(2, DownloadState::Paused),
        row(3, DownloadState::Placing),
    ];
    let mut s = screen(rows, Vec::new(), 1280.0, cx);
    s.click("downloads-filter-done");
    let shown: Vec<i64> = s
        .view
        .read_with(s.cx, |v, _| v.shown().iter().map(|i| i.id.raw()).collect());
    assert_eq!(shown, [1]);
    assert!(
        s.drawn("downloads-filter-seeding").is_some(),
        "none seeding"
    );
    // Adding to the library with nothing held: nothing to retry.
    assert_eq!(s.item(id(3)).acts(), [Act::Remove]);
    // Its last row goes: the Done segment stays, and stays picked.
    *s.control.rows.lock().unwrap() = vec![row(2, DownloadState::Paused)];
    s.changed();
    assert!(s.drawn("downloads-filter-done").is_some());
    assert_eq!(s.view.read_with(s.cx, |v, _| v.filter), Filter::Done);
    assert!(s.view.read_with(s.cx, |v, _| v.shown().is_empty()));
}

/// Done seeding, a cached episode keeps its files in the engine to be
/// played again: Play streams it.
#[gpui::test]
fn a_cached_episode_done_seeding_still_plays(cx: &mut TestAppContext) {
    let mut s = screen(
        vec![anime(1, DownloadState::Done, true)],
        vec![(1, vec![video(0, 7, Some(progress(true, 1_440_000)))])],
        1280.0,
        cx,
    );
    assert_eq!(s.item(id(1)).acts(), [Act::Play, Act::Keep, Act::Remove]);
    s.click(sel("play", id(1)));
    assert!(matches!(
        played(&mut s),
        Some(PlayRequest::Stream { file: 0, .. })
    ));
}

/// A stream starting from here that another play replaces fails with
/// nothing reported: Play works again once another episode is asked
/// for.
#[gpui::test]
fn play_works_again_once_another_play_replaces_the_one_starting(cx: &mut TestAppContext) {
    let mut s = screen(
        vec![anime(1, DownloadState::Seeding, true)],
        vec![(1, vec![video(0, 7, None)])],
        1280.0,
        cx,
    );
    let dir = tempfile::tempdir().unwrap();
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let playback = Arc::new(crate::services::playback::Playback::new(
        Arc::new(player::FakePlayer::new()),
        store.clone(),
        Arc::new(crate::services::playback::StoreSink(store)),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    ));
    s.services
        .update(s.cx, |services, _| services.set_playback(playback));
    let take = |s: &mut Screen<'_>| s.view.update(s.cx, |v, _| v.played.take());
    s.click(sel("play", id(1)));
    assert!(take(&mut s).is_some());
    s.click(sel("play", id(1)));
    assert_eq!(take(&mut s), None, "still starting");
    // Another episode asked for elsewhere: the one starting gives way.
    s.services.update(s.cx, |services, cx| {
        services.play_chapter(ChapterId::from_raw(9), "Example Anime - 9".into(), cx);
    });
    s.changed();
    s.click(sel("play", id(1)));
    assert!(take(&mut s).is_some(), "Play works again");
}

/// Starting a stream may wait a minute for its first bytes: a second
/// Play meanwhile starts nothing more, and Play works again once the
/// episode plays or fails.
#[gpui::test]
fn a_second_play_while_the_first_starts_does_nothing(cx: &mut TestAppContext) {
    let mut s = screen(
        vec![anime(1, DownloadState::Seeding, true)],
        vec![(1, vec![video(0, 7, None)])],
        1280.0,
        cx,
    );
    let dir = tempfile::tempdir().unwrap();
    let store = storage::Store::open(dir.path().join("library.sqlite3")).unwrap();
    let playback = Arc::new(crate::services::playback::Playback::new(
        Arc::new(player::FakePlayer::new()),
        store.clone(),
        Arc::new(crate::services::playback::StoreSink(store)),
        Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
    ));
    s.services
        .update(s.cx, |services, _| services.set_playback(playback));
    let take = |s: &mut Screen<'_>| s.view.update(s.cx, |v, _| v.played.take());
    let now = |episode| NowPlaying {
        episode,
        ..NowPlaying::default()
    };
    s.click(sel("play", id(1)));
    assert!(take(&mut s).is_some());
    s.click(sel("play", id(1)));
    assert_eq!(take(&mut s), None, "still starting");
    // What played before is still reported meanwhile: it is starting.
    s.services.update(s.cx, |services, _| {
        services.set_now_playing(Some(now(Some(Episode::Chapter(ChapterId::from_raw(9))))));
    });
    s.changed();
    s.click(sel("play", id(1)));
    assert_eq!(take(&mut s), None, "still starting after other news");
    // It failed: Play works again.
    s.services.update(s.cx, |services, _| {
        services.set_play_failed(crate::services::playback::PlaybackError::NotPlayable);
    });
    s.changed();
    s.click(sel("play", id(1)));
    assert!(take(&mut s).is_some());
    // It plays, then stops: Play works again.
    s.services.update(s.cx, |services, _| {
        services.set_now_playing(Some(now(Some(Episode::Streamed {
            download: id(1),
            file: 0,
        }))));
    });
    s.changed();
    s.services.update(s.cx, |services, _| {
        services.set_now_playing(Some(now(None)));
    });
    s.changed();
    s.click(sel("play", id(1)));
    assert!(take(&mut s).is_some());
}
