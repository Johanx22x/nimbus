// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An anime's Episodes list on its work page (flows G1, G6 and G8): the
//! tracker's rows with the files on disk and the cached streams, Play
//! and Find on each row, the resume bar, and the rows following what
//! plays. Every title and id is fictional; nothing plays for real.

use std::cell::RefCell;

use domain::{
    download::{
        AnimeFile, DownloadPurpose, DownloadSource, DownloadTarget, FileRole, InfoHash,
        NewDownload, NewFile,
    },
    episode::{EpisodeNumber, EpisodeRange, PlaybackPosition, Watched},
    ids::{ChapterId, DownloadId},
    playback::EpisodeProgress,
    time::Timestamp,
};

use super::*;
use crate::services::{
    PlayerState, activity,
    playback::{self, NowPlaying},
};
use crate::ui::{episode_list::Play, find_episodes::OpenFindEpisodes};

/// The lists: "Kite Season" (entry 1, 12 episodes, the page saying 9 is
/// the next to air) with 2 watched.
fn kite_watched_two() -> RemoteSnapshot {
    let mut anime = entries::entry(RKind::Anime, 1, "Kite Season", ListStatus::Current, 2);
    anime.media.episodes = Some(12);
    RemoteSnapshot {
        entries: vec![anime],
        ..RemoteSnapshot::default()
    }
}

impl Disk {
    /// Scans the library again with the anime `title` holding episodes
    /// `numbers`; returns the work's id.
    fn place_anime(&self, title: &str, numbers: &[u32]) -> WorkId {
        let numbers: Vec<_> = numbers
            .iter()
            .map(|&n| domain::library::Number::whole(n).unwrap())
            .collect();
        self.place_anime_numbered(title, &numbers)
    }

    /// [`Disk::place_anime`] with numbers that may not be whole.
    fn place_anime_numbered(&self, title: &str, numbers: &[domain::library::Number]) -> WorkId {
        use domain::library::{
            ChapterFile, ContentHash, MediaKind as Kind, ScannedChapter, ScannedLibrary,
            ScannedVideo, ScannedWork,
        };
        let chapters = numbers
            .iter()
            .map(|&n| {
                let mut hash = [0u8; 32];
                hash[..4].copy_from_slice(&n.thousandths().to_le_bytes());
                ScannedChapter {
                    volume: None,
                    number: Some(n),
                    title: None,
                    file: ChapterFile {
                        path: std::path::PathBuf::from(format!("{title}/Episode {n}.mkv")),
                        size: 10,
                        modified: Timestamp::from_millis(1),
                        hash: ContentHash::from_bytes(hash),
                    },
                    video: Some(ScannedVideo {
                        season: None,
                        companions: Vec::new(),
                    }),
                }
            })
            .collect();
        self.store
            .upsert_library(
                ScannedLibrary {
                    folder: self.dir.path().join("anime"),
                    works: vec![ScannedWork {
                        path: std::path::PathBuf::from(title),
                        title: title.into(),
                        kind: Kind::Anime,
                        chapters,
                    }],
                },
                Timestamp::from_millis(1),
            )
            .unwrap();
        self.store
            .works(None)
            .unwrap()
            .into_iter()
            .find(|w| w.title == title)
            .unwrap()
            .id
    }

    /// The chapter of episode `n` of `work`.
    fn episode(&self, work: WorkId, n: u32) -> ChapterId {
        self.store
            .chapters(work)
            .unwrap()
            .into_iter()
            .find(|c| c.number.map(domain::library::Number::floor) == Some(n))
            .unwrap()
            .id
    }

    /// Records playback of `chapter` at `pos` of `dur` seconds, watched
    /// or not.
    fn played(&self, chapter: ChapterId, pos: u64, dur: u64, watched: bool) {
        self.store
            .record_playback(chapter, progress(pos, dur, watched), None)
            .unwrap();
    }

    /// A download in the stream cache for entry 1, holding episode `n`
    /// as its file 0 with English subtitles (1) and an audio track (2),
    /// and episode `n + 1` as its file 3 with its own subtitles (4).
    fn cache(&self, n: u32) -> DownloadId {
        let new = NewDownload {
            info_hash: InfoHash::from_bytes(&[u8::try_from(n).unwrap(); 20]).unwrap(),
            kind: domain::library::MediaKind::Anime,
            name: format!("Kite Season - {n:02}"),
            source: DownloadSource::Magnet("magnet:?xt=urn:btih:example".into()),
            feed: None,
            release_title: format!("Kite Season - {n:02}"),
            target: Some(DownloadTarget {
                tracker: self.key.clone(),
                remote_id: crate::services::convert::to_domain_remote(tracker::RemoteId(1)),
            }),
            work: None,
            work_title: None,
            added_at: Timestamp::from_millis(1),
            purpose: DownloadPurpose::Cache,
        };
        let file = |index: u32, name: String, role, companion_of, episode: Option<u32>| NewFile {
            index,
            rel_path: name.into(),
            size: 100,
            selected: true,
            volumes: None,
            anime: Some(AnimeFile {
                role,
                companion_of,
                season: None,
                episodes: episode.map(|e| EpisodeRange::single(EpisodeNumber::whole(e).unwrap())),
            }),
        };
        let files = vec![
            file(
                0,
                format!("Kite Season - {n:02}.mkv"),
                FileRole::Video,
                None,
                Some(n),
            ),
            file(
                1,
                format!("Kite Season - {n:02}.en.ass"),
                FileRole::Subtitle,
                Some(0),
                None,
            ),
            file(
                2,
                format!("Kite Season - {n:02}.mka"),
                FileRole::Audio,
                Some(0),
                None,
            ),
            file(
                3,
                format!("Kite Season - {:02}.mkv", n + 1),
                FileRole::Video,
                None,
                Some(n + 1),
            ),
            file(
                4,
                format!("Kite Season - {:02}.en.ass", n + 1),
                FileRole::Subtitle,
                Some(3),
                None,
            ),
        ];
        self.store.download_add(&new, files).unwrap().id
    }
}

fn progress(pos: u64, dur: u64, watched: bool) -> EpisodeProgress {
    EpisodeProgress {
        position: PlaybackPosition::from_millis(pos * 1000, dur * 1000).ok(),
        played_ms: None,
        watched: watched.then_some(Watched {
            at: Timestamp::from_millis(2),
        }),
        updated_at: Timestamp::from_millis(2),
    }
}

/// "Kite Season" on disk with episodes 3 and 4, linked to entry 1, its
/// page open at `size`.
fn kite_on_disk<'a>(
    cx: &'a mut TestAppContext,
    disk: &Disk,
    size: (f32, f32),
    before: impl FnOnce(&Disk, WorkId),
) -> (Rig<'a>, WorkId) {
    let fake = fixtures::fake();
    let work = disk.place_anime("Kite Season", &[3, 4]);
    disk.link(work, 1);
    before(disk, work);
    let rig = rig_on_disk_at(
        cx,
        &fake,
        disk,
        kite_watched_two(),
        WorkKey::Local(work),
        size,
    );
    (rig, work)
}

/// What the page asked the root for.
#[derive(Default)]
struct Requests {
    finds: Vec<OpenFindEpisodes>,
    mpv: usize,
    here: usize,
}

impl Rig<'_> {
    fn listen(&mut self) -> Rc<RefCell<Requests>> {
        let asked: Rc<RefCell<Requests>> = Rc::default();
        let (a, b, c) = (asked.clone(), asked.clone(), asked.clone());
        self.cx.update(|_, cx| {
            cx.subscribe(&self.view, move |_, open: &OpenFindEpisodes, _| {
                a.borrow_mut().finds.push(open.clone());
            })
            .detach();
            cx.subscribe(&self.view, move |_, _: &MpvNeeded, _| {
                b.borrow_mut().mpv += 1;
            })
            .detach();
            cx.subscribe(&self.view, move |_, _: &PlayingHere, _| {
                c.borrow_mut().here += 1;
            })
            .detach();
        });
        asked
    }

    fn services(&mut self) -> Entity<Services> {
        self.view.read_with(self.cx, |v, _| v.services.clone())
    }

    /// A player is there: playback over a fake player on `disk`'s store.
    fn player_ready(&mut self, disk: &Disk) {
        let playback = Arc::new(playback::Playback::new(
            Arc::new(player::FakePlayer::new()),
            disk.store.clone(),
            Arc::new(playback::StoreSink(disk.store.clone())),
            Arc::new(|| Timestamp::from_millis(1_800_000_000_000)),
        ));
        let services = self.services();
        services.update(self.cx, |s, cx| {
            s.apply(
                Event::Player(PlayerState::Ready {
                    version: player::process::MIN_VERSION,
                    path: std::path::PathBuf::from("/opt/player/bin/mpv"),
                    playback,
                }),
                cx,
            );
        });
        self.draw();
    }

    /// The player reports `now`.
    fn playing(&mut self, episode: Option<playback::Episode>, at: Option<(f64, f64)>) {
        let mut snapshot = player::Snapshot::default();
        if let Some((pos, dur)) = at {
            snapshot.position = player::ipc::MediaTime::from_secs(pos);
            snapshot.duration = player::ipc::MediaTime::from_secs(dur);
        }
        let services = self.services();
        services.update(self.cx, |s, cx| {
            s.apply(
                Event::NowPlaying(Arc::new(NowPlaying {
                    episode,
                    snapshot,
                    ..NowPlaying::default()
                })),
                cx,
            );
        });
        self.draw();
    }
}

#[gpui::test]
fn an_anime_on_disk_lists_every_episode_with_play_and_find(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, work) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let (three, four) = (disk.episode(work, 3), disk.episode(work, 4));
    let rows = rig.items();
    assert_eq!(rows.len(), 12, "the tracker's twelve, the files among them");
    assert_eq!(rig.row(1).state, State::Done);
    assert_eq!(rig.row(3).state, State::Next);
    assert_eq!(rig.row(3).watch.play, Some(Play::Chapter(three)));
    assert_eq!(rig.row(4).watch.play, Some(Play::Chapter(four)));
    assert!(!rig.row(4).watch.find);
    assert_eq!(rig.row(5).watch.play, Some(Play::Episode(5)));
    assert!(rig.row(5).watch.find);
    assert_eq!(rig.row(9).state, State::NotAired);
    assert_eq!(rig.row(9).watch.play, None);
    assert!(rig.has("work-row-play-3") && rig.has("work-row-play-5"));
    assert!(rig.has("work-row-find-5"));
    assert!(!rig.has("work-row-find-3"), "on disk: no Find");
    assert!(!rig.has("work-row-play-9"), "not out yet: no Play");
    // The leading action column comes before the number.
    let play = rig.bounds("work-row-play-5").unwrap();
    let row = rig.bounds("work-row-5").unwrap();
    assert!(play.left() < row.left() + px(16.0 + 44.0));
}

/// Play after a look that found no mpv looks again: mpv found, the
/// episode plays, with no dialog.
#[gpui::test]
fn play_looks_for_mpv_again_and_plays(cx: &mut TestAppContext) {
    use crate::services::fake_player::{Looks, setup, take};
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let asked = rig.listen();
    let looks = Looks::new(false);
    let services = rig.services();
    let events = services.update(rig.cx, |s, _| {
        let events = s.fake_player_looks(disk.store.clone(), &looks);
        s.start_playback(setup(true));
        events
    });
    take(&services, &events, true, rig.cx);
    services.update(rig.cx, |s, _| s.age_player_look());
    looks.find(true);
    rig.click("work-row-play-3");
    assert_eq!(asked.borrow().mpv, 0, "no dialog while it looks");
    take(&services, &events, true, rig.cx);
    assert_eq!(asked.borrow().mpv, 0);
    assert_eq!(asked.borrow().here, 1, "the play went ahead");
    // The file is not there: the new player's playback says so, not
    // a missing mpv.
    services.read_with(rig.cx, |s, _| {
        assert!(matches!(s.player_state(), PlayerState::Ready { .. }));
        assert!(!matches!(
            s.play_failed(),
            Some(playback::PlaybackError::Player)
        ));
    });
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.asked),
        crate::ui::work::Asked::Played
    );
}

#[gpui::test]
fn play_with_no_mpv_says_mpv_is_needed(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let asked = rig.listen();
    assert!(!rig.has("work-play-notice"));
    rig.click("work-row-play-3");
    assert_eq!(asked.borrow().mpv, 1);
    assert!(rig.has("work-play-notice"));
    assert_eq!(
        rig.view.read_with(rig.cx, |v, _| v.asked),
        crate::ui::work::Asked::NoMpv
    );
    // Not on disk either: still mpv first, no search.
    rig.click("work-row-play-5");
    assert_eq!(asked.borrow().mpv, 2);
    assert_eq!(asked.borrow().finds.len(), 0);
}

#[gpui::test]
fn play_on_disk_goes_to_the_player_which_says_why_it_failed(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let asked = rig.listen();
    rig.player_ready(&disk);
    // A failure from before, of another page, is not this page's.
    let services = rig.services();
    services.update(rig.cx, |s, cx| {
        s.apply(
            Event::PlayFailed(Arc::new(playback::PlaybackError::NotPlayable)),
            cx,
        );
    });
    rig.draw();
    assert!(!rig.has("work-play-notice"));
    rig.click("work-row-play-3");
    rig.draw();
    assert_eq!(asked.borrow().mpv, 0);
    assert_eq!(asked.borrow().here, 1, "a one-click Play picking gives way");
    // The file is not there: the player's service says so.
    assert!(services.read_with(rig.cx, |s, _| s.play_failed().is_some()));
    assert!(rig.has("work-play-notice"));
}

#[gpui::test]
fn play_on_an_episode_not_on_disk_asks_for_a_pick_and_find_for_the_list(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let asked = rig.listen();
    rig.player_ready(&disk);
    rig.click("work-row-play-5");
    rig.click("work-row-find-6");
    assert_eq!(asked.borrow().here, 0, "nothing plays here yet");
    let finds = &asked.borrow().finds;
    assert_eq!(finds.len(), 2);
    assert_eq!(finds[0].episode, EpisodeNumber::whole(5));
    let prefs = finds[0].auto.as_ref().expect("one-click Play picks");
    assert!(!prefs.always_choose);
    assert_eq!(finds[0].title, "Kite Season");
    assert_eq!(finds[1].episode, EpisodeNumber::whole(6));
    assert_eq!(finds[1].auto, None, "Find opens the list");
    assert!(finds[1].unsure.is_none());
}

/// Other releases, on a row on disk and on a cached one, opens the
/// release list for that episode by hand.
#[gpui::test]
fn other_releases_on_a_row_on_disk_or_cached_opens_the_list(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |disk, _| {
        disk.cache(6);
    });
    let asked = rig.listen();
    assert!(!rig.has("work-row-releases-5"), "not on disk: Find");
    rig.click("work-row-releases-3");
    rig.click("work-row-releases-6");
    let finds = &asked.borrow().finds;
    assert_eq!(finds.len(), 2);
    for (open, n) in finds.iter().zip([3, 6]) {
        assert_eq!(open.episode, EpisodeNumber::whole(n));
        assert_eq!(open.title, "Kite Season");
        assert!(open.auto.is_none() && open.unsure.is_none(), "by hand");
    }
    assert_eq!(asked.borrow().here, 0, "nothing plays");
}

#[gpui::test]
fn a_partly_watched_episode_shows_its_bar_and_the_header_continues_it(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |disk, work| {
        disk.played(disk.episode(work, 3), 760, 1420, false);
    });
    let three = rig.row(3);
    assert_eq!(three.watch.resume, Some(535));
    assert_eq!(three.state, State::Next);
    assert_eq!(three.note.as_deref(), Some("Next · 12:40"));
    assert!(rig.has("work-row-resume-3"));
    assert!(!rig.has("work-row-resume-4"));
    assert!(rig.has("work-play"));
    let text = rig.cx.update(|_, cx| {
        let rows = rig.view.read(cx).rows.as_ref().unwrap().1.clone();
        header_play(&rows)
    });
    assert_eq!(
        text.map(|(_, h)| h),
        Some(HeaderPlay {
            number: 3,
            resume: Some(760)
        })
    );
}

#[gpui::test]
fn the_header_plays_the_next_and_find_leads_once_all_is_watched(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let asked = rig.listen();
    rig.player_ready(&disk);
    rig.click("work-play");
    assert_eq!(asked.borrow().mpv, 0);
    // Episode 3 is on disk: it went to the player, not to a search.
    assert_eq!(asked.borrow().finds.len(), 0);
    assert!(rig.has("work-find-episodes"));
    // With every aired episode watched, nothing is left to play.
    let rows: Vec<ListItem> = (1..=3)
        .map(|n| {
            ListItem::Row(ListRow {
                number: Some(n),
                shown: n.to_string().into(),
                title: SharedString::default(),
                date: None,
                state: if n < 3 { State::Done } else { State::NotAired },
                note: None,
                chapter: None,
                watch: episode_list::Watch::default(),
            })
        })
        .collect();
    assert_eq!(header_play(&rows), None);
}

#[gpui::test]
fn the_rows_follow_playback(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, work) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    let four = disk.episode(work, 4);
    rig.player_ready(&disk);
    rig.playing(
        Some(playback::Episode::Chapter(four)),
        Some((300.0, 1000.0)),
    );
    assert_eq!(rig.row(4).watch.resume, Some(300), "the player's position");
    rig.playing(
        Some(playback::Episode::Chapter(four)),
        Some((500.0, 1000.0)),
    );
    assert_eq!(rig.row(4).watch.resume, Some(500));
    // Episode 3 was watched meanwhile; playback ends: the rows are read
    // again, and the next moves (G6).
    disk.played(disk.episode(work, 3), 1400, 1420, true);
    disk.played(four, 500, 1000, false);
    rig.playing(None, None);
    assert_eq!(rig.row(3).state, State::Done);
    assert_eq!(rig.row(4).state, State::Next);
    assert_eq!(rig.row(4).watch.resume, Some(500), "the saved position");
}

#[gpui::test]
fn a_cached_stream_plays_from_the_cache_and_shows_while_it_streams(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let id = RefCell::new(None);
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |disk, _| {
        *id.borrow_mut() = Some(disk.cache(6));
    });
    let id = id.into_inner().unwrap();
    let six = rig.row(6);
    assert_eq!(
        six.watch.play,
        Some(Play::Cached {
            download: id,
            file: 0
        })
    );
    assert_eq!(six.note.as_deref(), Some("Cached"));
    assert!(!six.watch.find);
    // What plays with it: its own subtitles and audio, not the next's.
    let companions = rig.view.read_with(rig.cx, |v, _| {
        let c = v.cached.iter().find(|c| c.number == 6).unwrap();
        c.companions
            .iter()
            .map(|c| (c.file, c.role))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        companions,
        [
            (1, domain::library::CompanionRole::Subtitle),
            (2, domain::library::CompanionRole::Audio)
        ]
    );
    assert_eq!(
        rig.row(7).watch.play,
        Some(Play::Cached {
            download: id,
            file: 3
        })
    );
    // It streams: the service reports what has arrived.
    let services = rig.services();
    services.update(rig.cx, |s, cx| {
        s.apply(
            Event::Downloads(vec![activity::Download {
                id: u64::try_from(id.raw()).unwrap(),
                name: "Kite Season - 06".into(),
                progress: 0.38,
                rate: 1,
                peers: 3,
                paused: false,
                eta: None,
                remote: Some(RemoteKey {
                    kind: RKind::Anime,
                    id: tracker::RemoteId(1),
                }),
                work: None,
            }]),
            cx,
        );
    });
    rig.playing(
        Some(playback::Episode::Streamed {
            download: id,
            file: 0,
        }),
        Some((60.0, 1200.0)),
    );
    let six = rig.row(6);
    assert!(six.watch.live);
    assert_eq!(six.note.as_deref(), Some("Streaming · 38%"));
    assert_eq!(six.watch.resume, Some(50));
    assert!(rig.has("work-row-live-6") && !rig.has("work-row-play-6"));
}

/// The list at `w` px: within the screen, no wider than its maximum,
/// Play and Find inside it, the dates only when `dated`.
fn fits(cx: &mut TestAppContext, w: f32, dated: bool) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (w, 900.0), |_, _| {});
    rig.click("work-tab-episodes");
    let list = rig.bounds("work-list").expect("the list");
    assert!(list.size.width <= px(episode_list::LIST_MAX), "{list:?}");
    assert!(list.right() <= rig.right + px(0.5), "{list:?}");
    assert!(list.left() >= rig.left - px(0.5), "{list:?}");
    let play = rig.bounds("work-row-play-5").expect("Play");
    let find = rig.bounds("work-row-find-5").expect("Find");
    assert!(
        play.left() >= list.left() && find.right() <= list.right() + px(0.5),
        "{w}: {play:?} {find:?} in {list:?}"
    );
    // A row on disk with its chip and Other releases, side by side.
    let releases = rig.bounds("work-row-releases-3").expect("Other releases");
    let chip = rig.bounds("work-row-state-3").expect("its chip");
    assert!(releases.right() <= list.right() + px(0.5), "{releases:?}");
    assert!(
        chip.right() <= releases.left() + px(0.5),
        "{chip:?} {releases:?}"
    );
    assert_eq!(rig.has("work-row-date-5"), dated);
}

#[gpui::test]
fn at_360_px_the_dates_go_and_the_rest_fits(cx: &mut TestAppContext) {
    fits(cx, 360.0, false);
}

#[gpui::test]
fn at_2560_px_the_list_keeps_its_width_and_its_dates(cx: &mut TestAppContext) {
    fits(cx, 2560.0, true);
}

#[gpui::test]
fn a_stream_cached_while_the_page_is_open_shows_on_its_row(cx: &mut TestAppContext) {
    let disk = Disk::new();
    let (mut rig, _) = kite_on_disk(cx, &disk, (1600.0, 900.0), |_, _| {});
    assert_eq!(rig.row(6).watch.play, Some(Play::Episode(6)));
    let id = disk.cache(6);
    // The download service reports a download for another work: nothing
    // to read again.
    let report = |remote: u64| activity::Download {
        id: u64::try_from(id.raw()).unwrap(),
        name: "Kite Season - 06".into(),
        progress: 0.0,
        rate: 0,
        peers: 0,
        paused: false,
        eta: None,
        remote: Some(RemoteKey {
            kind: RKind::Anime,
            id: tracker::RemoteId(remote),
        }),
        work: None,
    };
    let services = rig.services();
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Downloads(vec![report(3)]), cx);
    });
    rig.draw();
    assert_eq!(rig.row(6).watch.play, Some(Play::Episode(6)));
    services.update(rig.cx, |s, cx| {
        s.apply(Event::Downloads(vec![report(1)]), cx);
    });
    rig.draw();
    assert_eq!(
        rig.row(6).watch.play,
        Some(Play::Cached {
            download: id,
            file: 0
        })
    );
}

#[test]
fn a_file_of_no_length_yet_has_no_position() {
    let mut snapshot = player::Snapshot::default();
    snapshot.position = player::ipc::MediaTime::from_secs(0.0);
    snapshot.duration = player::ipc::MediaTime::from_secs(0.0);
    let now = NowPlaying {
        episode: Some(playback::Episode::Chapter(ChapterId::from_raw(1))),
        snapshot: snapshot.clone(),
        ..NowPlaying::default()
    };
    assert_eq!(live_of(Some(&now), &[]).unwrap().at, None);
    snapshot.position = player::ipc::MediaTime::from_secs(5.0);
    snapshot.duration = player::ipc::MediaTime::from_secs(0.0);
    let now = NowPlaying {
        episode: now.episode,
        snapshot,
        ..NowPlaying::default()
    };
    assert_eq!(live_of(Some(&now), &[]).unwrap().at, None);
    assert_eq!(live_of(None, &[]), None);
}

#[gpui::test]
fn an_episode_numbered_a_half_has_a_row_of_its_own(cx: &mut TestAppContext) {
    use domain::library::Number;
    let disk = Disk::new();
    let fake = fixtures::fake();
    // Episode 4 and a recap numbered 5.5; episode 5 is not on disk.
    let work = disk.place_anime_numbered(
        "Kite Season",
        &[Number::whole(4).unwrap(), Number::from_thousandths(5_500)],
    );
    disk.link(work, 1);
    let recap = disk
        .store
        .chapters(work)
        .unwrap()
        .into_iter()
        .find(|c| c.number == Some(Number::from_thousandths(5_500)))
        .unwrap()
        .id;
    let mut rig = rig_on_disk_at(
        cx,
        &fake,
        &disk,
        kite_watched_two(),
        WorkKey::Local(work),
        (1600.0, 900.0),
    );
    assert_eq!(
        rig.row(5).watch.play,
        Some(Play::Episode(5)),
        "episode 5 is not the recap"
    );
    let rows = rig.items();
    let half: Vec<_> = rows
        .iter()
        .filter_map(|i| i.row())
        .filter(|r| r.chapter == Some(recap))
        .collect();
    assert_eq!(half.len(), 1);
    assert_eq!(half[0].shown, "5.5");
    assert_eq!(half[0].number, None, "no whole episode to find or name");
    assert_eq!(half[0].watch.play, Some(Play::Chapter(recap)));
}

/// A page watches the downloads picked for its entry and those its
/// cached episodes are in, as a batch picked for another season.
#[test]
fn a_page_watches_the_downloads_its_cached_episodes_are_in() {
    let key = |id| RemoteKey {
        kind: RKind::Anime,
        id: tracker::RemoteId(id),
    };
    let report = |id: u64, remote: u64| activity::Download {
        id,
        name: "Kite Season".into(),
        progress: 0.0,
        rate: 0,
        peers: 0,
        paused: false,
        eta: None,
        remote: Some(key(remote)),
        work: None,
    };
    let downloads = [report(1, 1), report(2, 2), report(3, 2)];
    assert_eq!(downloads_of(&downloads, key(1), &[]), [1]);
    let cached = CachedEpisode {
        download: DownloadId::from_raw(3),
        file: 1,
        number: 4,
        playback: None,
        companions: Vec::new(),
    };
    assert_eq!(downloads_of(&downloads, key(1), &[cached]), [1, 3]);
}
