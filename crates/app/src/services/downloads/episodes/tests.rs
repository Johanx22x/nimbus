// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The episodes of anime downloads, from files made here. Fictional
//! names only.

use std::collections::BTreeMap;

use domain::download::{DownloadPurpose, PlacedFile};
use domain::episode::{EpisodeNumber, PlaybackPosition, Watched};
use std::os::unix::fs::DirBuilderExt as _;
use std::sync::Arc;

use domain::library::{
    ChapterFile, ContentHash, Number, ScannedChapter, ScannedLibrary, ScannedVideo, ScannedWork,
};
use domain::time::Timestamp;
use storage::Store;
use torrent::Source;
use torrent::metainfo::Metainfo;
use tracker::sync::WorkKey;
use tracker::{MediaKind as RemoteKind, RemoteId};

use super::*;
use crate::services::downloads::tests::{Fixture, torrent_bytes};
use crate::services::downloads::{NoLibrary, StartRequest};

fn ep(n: u32) -> EpisodeNumber {
    EpisodeNumber::whole(n).unwrap()
}

fn range(a: u32, b: u32) -> EpisodeRange {
    EpisodeRange::new(ep(a), ep(b)).unwrap()
}

fn file(index: u32, name: &str, anime: AnimeFile) -> DownloadFile {
    DownloadFile {
        index,
        rel_path: PathBuf::from("Example Anime").join(name),
        size: 100,
        selected: true,
        volumes: None,
        anime: Some(anime),
        playback: None,
        last_played_at: None,
        status: FileStatus::Pending,
        intent: None,
        placed: None,
    }
}

fn video(index: u32, name: &str, episodes: Option<EpisodeRange>) -> DownloadFile {
    file(
        index,
        name,
        AnimeFile {
            role: FileRole::Video,
            companion_of: None,
            season: None,
            episodes,
        },
    )
}

fn companion(index: u32, name: &str, role: FileRole, of: u32) -> DownloadFile {
    file(
        index,
        name,
        AnimeFile {
            role,
            companion_of: Some(of),
            season: None,
            episodes: None,
        },
    )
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

fn placed(mut f: DownloadFile, path: &str) -> DownloadFile {
    f.status = FileStatus::Placed;
    f.placed = Some(PlacedFile {
        path: PathBuf::from(path),
        modified: Timestamp::from_millis(3),
        hash: ContentHash::from_bytes([7; 32]),
    });
    f
}

#[test]
fn videos_come_in_episode_order_with_extras_last() {
    let files = [
        video(0, "Extra.mkv", None),
        video(1, "Example Anime - 03.mkv", Some(range(3, 3))),
        video(2, "Example Anime - 01.mkv", Some(range(1, 1))),
        companion(3, "Example Anime - 01.ass", FileRole::Subtitle, 2),
        file(
            4,
            "Fonts/a.ttf",
            AnimeFile {
                role: FileRole::Font,
                companion_of: Some(2),
                season: None,
                episodes: None,
            },
        ),
    ];
    let e = Episodes::of(&files, &[]);
    let order: Vec<u32> = e.files.iter().map(|f| f.file).collect();
    assert_eq!(order, [2, 1, 0]);
    assert_eq!(e.coverage(), Some(range(1, 3)));
}

#[test]
fn seasons_order_before_episodes_and_equal_numbers_by_index() {
    let mut s2 = video(0, "S2 - 01.mkv", Some(range(1, 1)));
    s2.anime.as_mut().unwrap().season = Some(Season::new(2));
    let mut s1 = video(1, "S1 - 05.mkv", Some(range(5, 5)));
    s1.anime.as_mut().unwrap().season = Some(Season::new(1));
    let mut s1b = video(2, "S1 - 05 again.mkv", Some(range(5, 5)));
    s1b.anime.as_mut().unwrap().season = Some(Season::new(1));
    let e = Episodes::of(&[s2, s1b, s1], &[]);
    let order: Vec<u32> = e.files.iter().map(|f| f.file).collect();
    assert_eq!(order, [1, 2, 0]);
}

#[test]
fn unselected_and_non_video_files_are_not_episodes() {
    let mut skipped = video(0, "Example Anime - 01.mkv", Some(range(1, 1)));
    skipped.selected = false;
    let mut other = video(1, "Example Anime - 02.mkv", Some(range(2, 2)));
    other.anime.as_mut().unwrap().role = FileRole::Other;
    let mut manga = video(2, "Example Anime - 03.mkv", None);
    manga.anime = None;
    let e = Episodes::of(&[skipped, other, manga], &[]);
    assert_eq!(e.files, []);
    assert_eq!(e.coverage(), None);
    assert!(!e.watched(), "nothing to have watched");
    assert_eq!(e.next(true), None);
}

#[test]
fn coverage_spans_every_range() {
    let files = [
        video(0, "a.mkv", Some(range(5, 6))),
        video(1, "b.mkv", Some(range(9, 12))),
        video(2, "c.mkv", Some(range(7, 8))),
    ];
    assert_eq!(Episodes::of(&files, &[]).coverage(), Some(range(5, 12)));
    let one = [video(0, "a.mkv", Some(range(4, 4)))];
    assert_eq!(Episodes::of(&one, &[]).coverage(), Some(range(4, 4)));
}

#[test]
fn companions_are_the_videos_own_with_language_and_label() {
    let files = [
        video(0, "Example Anime - 01.mkv", Some(range(1, 1))),
        video(1, "Example Anime - 02.mkv", Some(range(2, 2))),
        companion(2, "Example Anime - 01.Signs.en.ass", FileRole::Subtitle, 0),
        companion(3, "Example Anime - 02.es.ass", FileRole::Subtitle, 1),
        companion(4, "Commentary.mka", FileRole::Audio, 0),
        {
            let mut f = companion(5, "Example Anime - 01.pt.ass", FileRole::Subtitle, 0);
            f.selected = false;
            f
        },
    ];
    let e = Episodes::of(&files, &[]);
    assert_eq!(
        e.files[0].companions,
        [
            StreamedCompanion {
                file: 2,
                role: CompanionRole::Subtitle,
                language: Some("en".into()),
                label: Some("Signs".into()),
            },
            StreamedCompanion {
                file: 4,
                role: CompanionRole::Audio,
                language: None,
                label: Some("Commentary".into()),
            },
        ]
    );
    assert_eq!(e.files[1].companions.len(), 1);
    assert_eq!(e.files[1].companions[0].language.as_deref(), Some("es"));
}

#[test]
fn a_companion_name_not_starting_with_its_videos_keeps_its_stem() {
    assert_eq!(suffix("Episode 01.mkv", "Episode 01.en.ass"), "en");
    assert_eq!(suffix("Episode 01.mkv", "Episode 010.ass"), "Episode 010");
    assert_eq!(suffix("Episode 01.mkv", "English.ass"), "English");
}

#[test]
fn next_is_the_first_not_watched_or_the_first() {
    let mut one = video(0, "a.mkv", Some(range(1, 1)));
    one.playback = Some(progress(true, 1_400_000));
    let mut two = video(1, "b.mkv", Some(range(2, 2)));
    two.playback = Some(progress(false, 60_000));
    let three = video(2, "c.mkv", Some(range(3, 3)));
    let e = Episodes::of(&[one.clone(), two.clone(), three], &[]);
    assert_eq!(e.next(true).map(|f| f.file), Some(1));
    assert!(!e.watched());
    let mut two_done = two;
    two_done.playback = Some(progress(true, 1_440_000));
    let all = Episodes::of(&[one, two_done], &[]);
    assert!(all.watched());
    assert_eq!(
        all.next(true).map(|f| f.file),
        Some(0),
        "all watched: first"
    );
}

#[test]
fn a_placed_video_plays_its_chapter_with_the_chapters_progress() {
    let mut one = placed(
        video(0, "Example Anime - 01.mkv", Some(range(1, 1))),
        "Example Anime/Example Anime - 01.mkv",
    );
    one.playback = Some(progress(false, 5_000));
    let two = placed(
        video(1, "Example Anime - 02.mkv", Some(range(2, 2))),
        "Example Anime/Example Anime - 02.mkv",
    );
    // Its path is recorded, but it is not placed (yet).
    let mut three = video(2, "Example Anime - 03.mkv", Some(range(3, 3)));
    three.placed = two.placed.clone();
    let library = [
        LibraryEpisode {
            chapter: ChapterId::from_raw(11),
            path: PathBuf::from("Example Anime/Example Anime - 01.mkv"),
            progress: Some(progress(true, 1_440_000)),
        },
        LibraryEpisode {
            chapter: ChapterId::from_raw(12),
            path: PathBuf::from("Example Anime/Example Anime - 02.mkv"),
            progress: None,
        },
    ];
    let e = Episodes::of(&[one, two, three], &library);
    assert_eq!(e.files[0].chapter, Some(ChapterId::from_raw(11)));
    assert!(
        e.files[0].watched(),
        "the chapter's progress, not the file's"
    );
    assert_eq!(e.files[1].chapter, Some(ChapterId::from_raw(12)));
    assert_eq!(e.files[1].progress, None);
    assert_eq!(e.files[2].chapter, None, "not placed");
    assert_eq!(e.next(true).map(|f| f.file), Some(1));
    // Without the engine's copy, only chapters play.
    assert_eq!(e.next(false).map(|f| f.file), Some(1));
    let only_watched = Episodes {
        files: vec![e.files[0].clone(), e.files[2].clone()],
    };
    assert_eq!(only_watched.next(false).map(|f| f.file), Some(0));
    assert_eq!(only_watched.next(true).map(|f| f.file), Some(2));
    let none = Episodes {
        files: vec![e.files[2].clone()],
    };
    assert_eq!(none.next(false), None);
}

#[test]
fn a_placed_video_with_no_chapter_keeps_its_own_progress() {
    let mut one = placed(video(0, "a.mkv", Some(range(1, 1))), "Example Anime/a.mkv");
    one.playback = Some(progress(false, 5_000));
    let e = Episodes::of(&[one], &[]);
    assert_eq!(e.files[0].chapter, None);
    assert_eq!(e.files[0].progress, Some(progress(false, 5_000)));
}

/// The download service with an anime root and a stream cache.
fn anime_fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir.path().join("cache/stream"))
        .unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    Fixture::build(
        dir,
        store,
        Arc::new(NoLibrary),
        Some((1 << 40, "cache/stream")),
    )
}

/// An anime download of episode 1 and its subtitles, then episode 2.
fn start_anime(fx: &Fixture, purpose: DownloadPurpose) -> DownloadId {
    let bytes = torrent_bytes(
        "Example Anime",
        &[
            ("Example Anime - 01.mkv", 4096),
            ("Example Anime - 01.en.ass", 64),
            ("Example Anime - 02.mkv", 4096),
        ],
        9,
    );
    let m = Metainfo::from_torrent(&bytes).unwrap();
    let anime = |role, companion_of, episodes| AnimeFile {
        role,
        companion_of,
        season: None,
        episodes,
    };
    fx.service
        .start(StartRequest {
            source: Source::Torrent(m.clone()),
            metainfo: m,
            selected: vec![0, 1, 2],
            work: Some(WorkKey {
                kind: RemoteKind::Anime,
                id: RemoteId(777),
            }),
            local_work: None,
            work_title: Some("Example Anime".into()),
            feed: None,
            release_title: "Example Anime - 01-02".into(),
            purpose,
            anime: BTreeMap::from([
                (0, anime(FileRole::Video, None, Some(range(1, 1)))),
                (1, anime(FileRole::Subtitle, Some(0), None)),
                (2, anime(FileRole::Video, None, Some(range(2, 2)))),
            ]),
            entries: BTreeMap::new(),
        })
        .unwrap()
}

/// A chapter of the scan at `path`.
fn scanned(path: &str, n: u32) -> ScannedChapter {
    ScannedChapter {
        volume: None,
        number: Number::whole(n),
        title: None,
        file: ChapterFile {
            path: PathBuf::from(path),
            size: 4096,
            modified: Timestamp::from_millis(1),
            hash: ContentHash::from_bytes([u8::try_from(n).unwrap(); 32]),
        },
        video: Some(ScannedVideo {
            season: None,
            companions: Vec::new(),
        }),
    }
}

#[test]
fn the_service_finds_the_chapters_of_placed_videos_only() {
    let fx = anime_fixture();
    let id = start_anime(&fx, DownloadPurpose::Download);
    let root = fx.dir.path().join("Anime");
    let one = "Example Anime/Example Anime - 01.mkv";
    let two = "Example Anime/Example Anime - 02.mkv";
    let scan = |chapters, at| {
        fx.store
            .upsert_library(
                ScannedLibrary {
                    folder: root.clone(),
                    works: vec![ScannedWork {
                        path: PathBuf::from("Example Anime"),
                        title: "Example Anime".into(),
                        kind: MediaKind::Anime,
                        chapters,
                    }],
                },
                Timestamp::from_millis(at),
            )
            .unwrap();
    };
    // Episode 2's chapter is scanned, then found missing; another
    // chapter of the work was never placed by this download.
    scan(
        vec![
            scanned(one, 1),
            scanned(two, 2),
            scanned("Example Anime/Example Anime - 03.mkv", 3),
        ],
        3,
    );
    scan(
        vec![
            scanned(one, 1),
            scanned("Example Anime/Example Anime - 03.mkv", 3),
        ],
        4,
    );
    let work = fx.store.works(None).unwrap()[0].id;
    let chapters = fx.store.chapters(work).unwrap();
    let chapter = |path: &str| {
        chapters
            .iter()
            .find(|c| c.file.path == Path::new(path))
            .unwrap()
            .id
    };
    fx.store
        .record_playback(chapter(one), progress(true, 1_440_000), None)
        .unwrap();
    // Before anything is placed, no chapter is looked for.
    fx.store.download_set_work(id, work).unwrap();
    let before = fx.service.episodes(id).unwrap();
    assert!(before.files.iter().all(|f| f.chapter.is_none()));
    fx.store.download_set_library_root(id, &root).unwrap();
    for (index, path) in [(0, one), (2, two)] {
        fx.store
            .download_intend_placement(id, index, Path::new(path))
            .unwrap();
        fx.store
            .download_mark_file(
                id,
                index,
                domain::download::Placement::Placed(PlacedFile {
                    path: PathBuf::from(path),
                    modified: Timestamp::from_millis(5),
                    hash: ContentHash::from_bytes([1; 32]),
                }),
            )
            .unwrap();
    }
    let e = fx.service.episodes(id).unwrap();
    assert_eq!(e.files[0].chapter, Some(chapter(one)));
    assert!(e.files[0].watched(), "the chapter's progress");
    assert_eq!(e.files[1].file, 2);
    assert_eq!(e.files[1].chapter, None, "its chapter is missing");
}

#[test]
fn the_service_reads_an_anime_downloads_episodes_and_none_for_manga() {
    let fx = anime_fixture();
    let manga = fx.start(1);
    assert_eq!(fx.service.episodes(manga).unwrap(), Episodes::default());
    let id = start_anime(&fx, DownloadPurpose::Cache);
    let e = fx.service.episodes(id).unwrap();
    assert_eq!(e.files.len(), 2);
    assert_eq!(e.files[0].file, 0);
    assert_eq!(e.coverage(), Some(range(1, 2)));
    assert_eq!(e.files[1].companions, []);
    assert_eq!(e.files[0].companions[0].file, 1);
    assert_eq!(e.files[0].companions[0].language.as_deref(), Some("en"));
    assert!(matches!(
        fx.service.episodes(DownloadId::from_raw(999)),
        Err(DownloadError::NotFound)
    ));
}

/// A chapter at the same relative path in another library folder is
/// not the placed file's: Play would open a different file there, and
/// the store hands no playback over to it either.
#[test]
fn a_chapter_of_the_work_in_another_folder_is_not_the_placed_files() {
    let fx = anime_fixture();
    let id = start_anime(&fx, DownloadPurpose::Download);
    let placed_into = fx.dir.path().join("Anime");
    let elsewhere = fx.dir.path().join("Elsewhere");
    let one = "Example Anime/Example Anime - 01.mkv";
    fx.store
        .upsert_library(
            ScannedLibrary {
                folder: elsewhere,
                works: vec![ScannedWork {
                    path: PathBuf::from("Example Anime"),
                    title: "Example Anime".into(),
                    kind: MediaKind::Anime,
                    chapters: vec![scanned(one, 1)],
                }],
            },
            Timestamp::from_millis(3),
        )
        .unwrap();
    let work = fx.store.works(None).unwrap()[0].id;
    fx.store.download_set_work(id, work).unwrap();
    fx.store
        .download_set_library_root(id, &placed_into)
        .unwrap();
    fx.store
        .download_intend_placement(id, 0, Path::new(one))
        .unwrap();
    fx.store
        .download_mark_file(
            id,
            0,
            domain::download::Placement::Placed(PlacedFile {
                path: PathBuf::from(one),
                modified: Timestamp::from_millis(5),
                hash: ContentHash::from_bytes([1; 32]),
            }),
        )
        .unwrap();
    let e = fx.service.episodes(id).unwrap();
    assert_eq!(e.files[0].file, 0);
    assert_eq!(e.files[0].chapter, None);
}
