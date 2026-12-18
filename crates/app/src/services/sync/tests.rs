// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{path::PathBuf, sync::Arc, time::SystemTime};

use domain::{
    ids::ChapterId,
    library::{
        ChapterFile, ContentHash, MediaKind as Kind, Number, ScannedChapter, ScannedLibrary,
        ScannedWork,
    },
    progress::ChapterProgress,
    time::Timestamp,
};
use storage::Store;
use tracker::{
    AccessToken, EntryUpdate, Error, ListOp, ListStatus, MediaKind, Progress, RemoteId, UserId,
    Viewer,
    fake::{self, FakeTracker, FakeWrite},
};

use super::*;
use crate::services::session::Fixed;

pub(crate) struct Fixture {
    pub _dir: tempfile::TempDir,
    pub store: Store,
    pub fake: Arc<FakeTracker>,
    pub backups: PathBuf,
}

pub(crate) fn token() -> AccessToken {
    AccessToken::parse("fake-session-token-0001").unwrap()
}

fn chapter(work: &str, n: u32) -> ScannedChapter {
    let mut hash = [0u8; 32];
    hash[..work.len().min(28)].copy_from_slice(&work.as_bytes()[..work.len().min(28)]);
    hash[31] = u8::try_from(n).unwrap();
    ScannedChapter {
        volume: None,
        number: Number::whole(n),
        title: None,
        file: ChapterFile {
            path: PathBuf::from(format!("{work}/c{n:03}.cbz")),
            size: 10,
            modified: Timestamp::from_millis(1),
            hash: ContentHash::from_bytes(hash),
        },
    }
}

/// A library with two series, and a tracker that has the first, a work
/// with the same title in the other kind, and an anime.
pub(crate) fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
    let works = ["Lantern Atlas", "Salt Road"]
        .into_iter()
        .map(|t| ScannedWork {
            path: PathBuf::from(t),
            title: t.into(),
            kind: Kind::Manga,
            chapters: (1..=4).map(|n| chapter(t, n)).collect(),
        })
        .collect();
    store
        .upsert_library(
            ScannedLibrary {
                folder: dir.path().join("library"),
                works,
            },
            Timestamp::from_millis(1),
        )
        .unwrap();
    let fake = Arc::new(FakeTracker::new(Viewer {
        id: UserId(7),
        name: "example-reader".into(),
    }));
    fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        1,
    ));
    fake.put_entry(fake::entry(
        MediaKind::Anime,
        11,
        "Salt Road",
        ListStatus::Planning,
        0,
    ));
    fake.put_entry(fake::entry(
        MediaKind::Anime,
        12,
        "Kite Season",
        ListStatus::Current,
        3,
    ));
    fake.set_custom_lists(MediaKind::Manga, &["Weekend reads"]);
    Fixture {
        backups: dir.path().join("backups"),
        _dir: dir,
        store,
        fake,
    }
}

pub(crate) fn engine(f: &Fixture, signed_in: bool) -> Engine {
    Engine::new(
        f.store.clone(),
        f.fake.clone(),
        Box::new(Fixed(signed_in.then(token))),
        f.backups.clone(),
    )
}

fn chapters_of(store: &Store, title: &str) -> Vec<ChapterId> {
    let work = store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.title == title)
        .unwrap();
    store
        .chapters(work.id)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect()
}

fn read(at: i64) -> ChapterProgress {
    ChapterProgress {
        page: 20,
        completed: true,
        updated_at: Timestamp::from_millis(at),
    }
}

fn now() -> SystemTime {
    SystemTime::now()
}

#[test]
fn a_pass_links_by_title_within_the_kind_and_mirrors_the_entry() {
    let f = fixture();
    let mut e = engine(&f, true);
    let report = e.cycle(now());
    assert!(report.links_changed);
    assert_eq!(report.status.notice(), None);
    assert_eq!(
        report.status.session,
        SessionState::SignedIn {
            name: "example-reader".into()
        }
    );
    let remote = report.remote.unwrap();
    assert_eq!(remote.entries.len(), 3);
    assert_eq!(remote.custom_lists[&MediaKind::Manga], ["Weekend reads"]);

    let works = f.store.works(None).unwrap();
    let atlas = works.iter().find(|w| w.title == "Lantern Atlas").unwrap();
    let road = works.iter().find(|w| w.title == "Salt Road").unwrap();
    let key = e.key().clone();
    let link = f.store.link(atlas.id, &key).unwrap().unwrap();
    assert_eq!(link.remote_id.as_str(), "10");
    assert_eq!(link.remote_progress, Some(1));
    // The anime of the same name is not a match for a manga.
    assert_eq!(f.store.link(road.id, &key).unwrap(), None);
    // Nothing was written to the tracker.
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());
}

#[test]
fn reading_queues_an_update_that_the_next_pass_pushes() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(
        !e.record_progress(chapters[0], read(10)).unwrap(),
        "chapter 1 is on the tracker already"
    );
    assert!(e.record_progress(chapters[2], read(20)).unwrap());
    assert_eq!(e.cycle(now()).status.pending, 0);
    let pushed: Vec<_> = f
        .fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => Some(u),
            _ => None,
        })
        .collect();
    assert_eq!(
        pushed,
        [EntryUpdate {
            entry: Some(tracker::EntryId(100_010)),
            kind: MediaKind::Manga,
            media: RemoteId(10),
            status: None,
            progress: Some(Progress {
                count: 3,
                volumes: 0
            }),
        }]
    );
}

#[test]
fn offline_changes_wait_and_go_out_once_the_tracker_answers() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read(20)).unwrap();

    f.fake.set_offline(true);
    let report = e.cycle(now());
    assert_eq!(report.status.notice(), Some(Notice::Waiting(1)));
    assert!(report.retry_in.is_some(), "a transport error is retried");
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());

    f.fake.set_offline(false);
    let report = e.cycle(now());
    assert_eq!(report.status.notice(), None);
    assert_eq!(f.fake.writes().len(), 1);
}

#[test]
fn a_rate_limit_keeps_the_change_and_waits_as_long_as_asked() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[3], read(20)).unwrap();
    // The session is open, so the first call of the pass is a list read.
    let wait = Duration::from_secs(90);
    f.fake.fail_next(Error::RateLimited {
        retry_in: Some(wait),
    });
    let report = e.cycle(now());
    assert_eq!(report.retry_in, Some(wait));
    assert_eq!(report.status.pending, 1);
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());
}

#[test]
fn a_refused_token_shows_expired_sign_in_and_keeps_changes() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read(20)).unwrap();
    f.fake.fail_next(Error::Unauthorized);
    let report = e.cycle(now());
    assert_eq!(report.status.session, SessionState::Expired);
    assert_eq!(report.status.notice(), Some(Notice::SignInExpired));
    assert_eq!(report.retry_in, None, "a refused token is not retried");
    assert_eq!(report.status.pending, 1);
}

#[test]
fn without_a_token_nothing_is_sent_and_the_sidebar_stays_quiet() {
    let f = fixture();
    let mut e = engine(&f, false);
    let report = e.cycle(now());
    assert_eq!(report.status.session, SessionState::SignedOut);
    assert_eq!(report.status.notice(), None);
    assert_eq!(f.fake.calls(), 0);
}

#[test]
fn creating_a_list_is_planned_without_writing_then_applied_with_a_backup() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let op = ListOp::CreateList {
        kind: MediaKind::Manga,
        name: "Lend to a friend".into(),
    };
    let planned = e.plan_list(&op, now()).unwrap();
    assert_eq!(planned.len(), 1);
    assert!(f.fake.writes().is_empty(), "a dry run writes nothing");
    assert!(!f.backups.exists(), "a dry run makes no backup");

    let remote = e.apply_list(&op, now()).unwrap();
    assert_eq!(
        remote.custom_lists[&MediaKind::Manga],
        ["Weekend reads", "Lend to a friend"]
    );
    assert!(std::fs::read_dir(&f.backups).unwrap().count() >= 1);

    let dup = ListOp::CreateList {
        kind: MediaKind::Manga,
        name: "weekend READS".into(),
    };
    assert!(matches!(
        e.plan_list(&dup, now()),
        Err(ListError::Tracker(Error::Conflict(_)))
    ));
}

#[test]
fn list_edits_need_a_session() {
    let f = fixture();
    let mut e = engine(&f, false);
    let op = ListOp::CreateList {
        kind: MediaKind::Anime,
        name: "Later".into(),
    };
    assert_eq!(e.plan_list(&op, now()), Err(ListError::SignedOut));
}

#[test]
fn auto_link_refuses_two_candidates() {
    let a = fake::entry(
        MediaKind::Manga,
        1,
        "Twin Peaks Road",
        ListStatus::Current,
        0,
    );
    let mut b = fake::entry(MediaKind::Manga, 2, "Other", ListStatus::Current, 0);
    b.media.synonyms = vec!["twin peaks: road".into()];
    let works = [(
        WorkId::from_raw(1),
        Kind::Manga,
        "Twin Peaks Road".to_owned(),
    )];
    assert_eq!(auto_link(&works, &[a.clone(), b]).len(), 0);
    assert_eq!(auto_link(&works, &[a]).len(), 1);
}
