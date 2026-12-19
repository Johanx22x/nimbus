// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::SystemTime};

use domain::{
    ids::ChapterId,
    library::{
        ChapterFile, ContentHash, MediaKind as Kind, Number, ScannedChapter, ScannedLibrary,
        ScannedWork,
    },
    progress::ChapterProgress,
    time::Timestamp,
};
use std::collections::BTreeSet;
use storage::Store;

use tracker::{
    AccessToken, EntryUpdate, Error, ListStatus, MediaKind, Progress, RemoteId, UserId, Viewer,
    fake::{self, FakeTracker, FakeWrite},
};

use super::*;
use crate::services::session::Fixed;

pub(crate) struct Fixture {
    pub dir: tempfile::TempDir,
    pub store: Store,
    pub fake: Arc<FakeTracker>,
    pub backups: PathBuf,
}

/// The fixture's account.
pub(crate) const OWNER: UserId = UserId(7);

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
        display_adult: None,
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
        dir,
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
    let op = ListEdit::Create {
        kind: MediaKind::Manga,
        name: "Lend to a friend".into(),
    };
    let planned = e.plan_list(&op, OWNER, now()).unwrap();
    assert_eq!(planned.len(), 1);
    assert!(f.fake.writes().is_empty(), "a dry run writes nothing");
    assert!(!f.backups.exists(), "a dry run makes no backup");

    let remote = e.apply_list(&op, OWNER, &planned, now()).unwrap();
    assert_eq!(
        remote.custom_lists[&MediaKind::Manga],
        ["Weekend reads", "Lend to a friend"]
    );
    assert!(std::fs::read_dir(&f.backups).unwrap().count() >= 1);

    let dup = ListEdit::Create {
        kind: MediaKind::Manga,
        name: "weekend READS".into(),
    };
    assert!(matches!(
        e.plan_list(&dup, OWNER, now()),
        Err(ListError::Tracker(Error::Conflict(_)))
    ));
}

#[test]
fn list_edits_need_a_session() {
    let f = fixture();
    let mut e = engine(&f, false);
    let op = ListEdit::Create {
        kind: MediaKind::Anime,
        name: "Later".into(),
    };
    assert_eq!(e.plan_list(&op, OWNER, now()), Err(ListError::SignedOut));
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
    let none = BTreeSet::new();
    assert_eq!(auto_link(&works, &[a.clone(), b], &none).len(), 0);
    assert_eq!(auto_link(&works, &[a], &none).len(), 1);
}

fn update_counts(f: &Fixture) -> Vec<u32> {
    f.fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => u.progress.map(|p| p.count),
            _ => None,
        })
        .collect()
}

#[test]
fn progress_read_before_the_work_was_linked_reaches_the_tracker() {
    let f = fixture();
    let mut e = engine(&f, true);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        assert!(!e.record_progress(*c, read(at)).unwrap(), "not linked yet");
    }
    e.cycle(now());
    assert_eq!(update_counts(&f), [3]);
}

#[test]
fn progress_lowered_on_the_tracker_is_not_pushed_back() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    e.cycle(now());
    assert_eq!(update_counts(&f), [3]);
    // The user starts over on the tracker.
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Repeating,
        0,
    ));
    let report = e.cycle(now());
    e.cycle(now());
    assert_eq!(update_counts(&f), [3], "nothing was pushed back");
    assert_eq!(report.status.pending, 0);
}

/// A second connection to the fixture's database, to break it on purpose.
fn sql(f: &Fixture, batch: &str) {
    rusqlite::Connection::open(f.dir.path().join("db.sqlite3"))
        .unwrap()
        .execute_batch(batch)
        .unwrap();
}

#[test]
fn reading_stores_the_progress_and_its_update_together() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    sql(
        &f,
        "CREATE TRIGGER refuse BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT, 'x'); END;",
    );
    assert!(e.record_progress(chapters[1], read(20)).is_err());
    assert_eq!(
        f.store.progress(chapters[1]).unwrap(),
        None,
        "no progress without its update"
    );
    sql(&f, "DROP TRIGGER refuse;");
    assert!(e.record_progress(chapters[1], read(20)).unwrap());
    assert!(f.store.progress(chapters[1]).unwrap().is_some());
    assert_eq!(
        f.store.outbox_dequeue(e.key(), 10).unwrap()[0]
            .update
            .chapters,
        2
    );
}

#[test]
fn progress_is_recorded_even_when_its_update_cannot_be_worked_out() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    // Links can no longer be read.
    sql(
        &f,
        "ALTER TABLE tracker_links RENAME TO tracker_links_gone;",
    );
    assert!(!e.record_progress(chapters[1], read(20)).unwrap());
    assert!(f.store.progress(chapters[1]).unwrap().is_some());
}

#[test]
fn the_catch_up_is_queued_before_the_link_is_stored() {
    let f = fixture();
    let mut e = engine(&f, true);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    // Storing the link fails, as a crash right there would.
    sql(
        &f,
        "CREATE TRIGGER refuse BEFORE INSERT ON tracker_links BEGIN SELECT RAISE(ABORT, 'x'); END;",
    );
    e.cycle(now());
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(rows.len(), 1, "the catch-up survived");
    assert_eq!(rows[0].update.chapters, 3);
}

#[test]
fn given_up_changes_never_crowd_out_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
    let title = |n: u32| format!("Shelf Work {n:02}");
    let works = (1..=22)
        .map(|n| ScannedWork {
            path: PathBuf::from(title(n)),
            title: title(n),
            kind: Kind::Manga,
            chapters: vec![chapter(&title(n), 1)],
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
        id: OWNER,
        name: "example-reader".into(),
        display_adult: None,
    }));
    for n in 1..=22 {
        fake.put_entry(fake::entry(
            MediaKind::Manga,
            u64::from(n),
            &title(n),
            ListStatus::Current,
            0,
        ));
    }
    let mut e = Engine::new(
        store.clone(),
        fake.clone(),
        Box::new(Fixed(Some(token()))),
        dir.path().join("backups"),
    );
    e.cycle(now());
    let ids: BTreeMap<String, WorkId> = store
        .works(None)
        .unwrap()
        .into_iter()
        .map(|w| (w.title, w.id))
        .collect();
    // Twenty-one old changes the tracker refused for good.
    for n in 1..=21 {
        let update = domain::outbox::ProgressUpdate {
            chapters: 1,
            volumes: None,
            status: None,
        };
        let id = store
            .outbox_enqueue(ids[&title(n)], e.key(), update, Timestamp::from_millis(2))
            .unwrap()
            .id;
        for _ in 0..MAX_ATTEMPTS {
            store.outbox_fail(id, "refused").unwrap();
        }
    }
    // And one new change.
    let last = store.chapters(ids[&title(22)]).unwrap()[0].id;
    assert!(e.record_progress(last, read(50)).unwrap());
    let report = e.cycle(now());
    let sent: Vec<_> = fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => Some(u.media),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [RemoteId(22)]);
    assert_eq!(report.status.refused, 21);
    assert_eq!(report.retry_in, None, "nothing is left waiting for a timer");
}

#[test]
fn a_transport_error_on_a_push_keeps_the_change_untried_and_retries() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read(20)).unwrap();
    f.fake
        .refuse_updates(RemoteId(10), Error::Transport("connection reset".into()));
    let report = e.cycle(now());
    assert!(
        report.retry_in.is_some(),
        "a failure that may pass is retried"
    );
    assert_eq!(report.status.pending, 1);
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(
        rows[0].attempts, 0,
        "a transport error does not count a try"
    );
}

/// A token that states it ends at 1 700 000 100 s.
fn expiring_token() -> AccessToken {
    AccessToken::parse("eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjE3MDAwMDAxMDB9.c2ln").unwrap()
}

#[test]
fn a_kept_session_whose_token_ran_out_is_not_used() {
    let f = fixture();
    let mut e = Engine::new(
        f.store.clone(),
        f.fake.clone(),
        Box::new(Fixed(Some(expiring_token()))),
        f.backups.clone(),
    );
    let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let report = e.cycle(at(1_700_000_100 - 60));
    assert!(matches!(
        report.status.session,
        SessionState::SignedIn { .. }
    ));
    let calls = f.fake.calls();
    let report = e.cycle(at(1_700_000_100 + 1));
    assert_eq!(report.status.session, SessionState::Expired);
    assert_eq!(report.status.notice(), Some(Notice::SignInExpired));
    assert_eq!(f.fake.calls(), calls, "the expired token was not sent");
}

#[test]
fn a_change_refused_for_good_fails_alone_and_stops_after_max_attempts() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        13,
        "Salt Road",
        ListStatus::Current,
        0,
    ));
    let mut e = engine(&f, true);
    e.cycle(now());
    f.fake.refuse_updates(RemoteId(10), Error::NotFound);
    let atlas = chapters_of(&f.store, "Lantern Atlas");
    let road = chapters_of(&f.store, "Salt Road");
    e.record_progress(atlas[1], read(20)).unwrap();
    e.record_progress(road[0], read(21)).unwrap();

    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [1], "the other change still went");
    assert_eq!(report.retry_in, None, "a refusal is not retried on a timer");
    assert_eq!(report.status.notice(), Some(Notice::Waiting(1)));

    for _ in 1..MAX_ATTEMPTS {
        e.cycle(now());
    }
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 0);
    assert_eq!(report.status.refused, 1);
    assert_eq!(report.status.notice(), Some(Notice::Refused(1)));
    let rows = f.store.outbox_dequeue(e.key(), 10).unwrap();
    assert_eq!(rows.len(), 1, "a refused change is kept");
    assert_eq!(rows[0].attempts, MAX_ATTEMPTS, "and no longer sent");
}

#[test]
fn auto_link_never_links_two_works_to_one_entry() {
    let entry = fake::entry(MediaKind::Manga, 1, "Paper Kite", ListStatus::Current, 0);
    let works = [
        (WorkId::from_raw(1), Kind::Manga, "Paper Kite".to_owned()),
        (WorkId::from_raw(2), Kind::Manga, "paper kite".to_owned()),
    ];
    let none = BTreeSet::new();
    assert_eq!(
        auto_link(&works, std::slice::from_ref(&entry), &none).len(),
        0
    );
    let taken = BTreeSet::from([tracker::sync::WorkKey {
        kind: MediaKind::Manga,
        id: RemoteId(1),
    }]);
    assert_eq!(
        auto_link(&works[..1], std::slice::from_ref(&entry), &taken).len(),
        0
    );
    assert_eq!(
        auto_link(&works[..1], std::slice::from_ref(&entry), &none).len(),
        1
    );
}

#[test]
fn a_refused_token_is_not_sent_again_until_a_sync_is_asked_for() {
    let f = fixture();
    let mut e = engine(&f, true);
    f.fake.fail_next(Error::Unauthorized);
    assert_eq!(e.cycle(now()).status.session, SessionState::Expired);
    let calls = f.fake.calls();
    assert_eq!(e.cycle(now()).status.session, SessionState::Expired);
    assert_eq!(f.fake.calls(), calls, "the refused token was not sent");
    e.reset_session();
    assert!(matches!(
        e.cycle(now()).status.session,
        SessionState::SignedIn { .. }
    ));
}

#[test]
fn a_list_edit_for_another_account_is_refused() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let op = ListEdit::Create {
        kind: MediaKind::Manga,
        name: "Later".into(),
    };
    assert!(matches!(
        e.plan_list(&op, UserId(8), now()),
        Err(ListError::Tracker(Error::WrongAccount {
            expected: 8,
            token_owner: 7
        }))
    ));
    assert!(!f.backups.exists());
}

#[test]
fn confirm_sends_nothing_when_the_lists_changed_since_the_review() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let op = ListEdit::Create {
        kind: MediaKind::Manga,
        name: "Later".into(),
    };
    let planned = e.plan_list(&op, OWNER, now()).unwrap();
    // A list is made on the web in the meantime.
    f.fake
        .set_custom_lists(MediaKind::Manga, &["Weekend reads", "Gifts"]);
    assert_eq!(
        e.apply_list(&op, OWNER, &planned, now()),
        Err(ListError::Changed)
    );
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());
}

#[test]
fn adding_to_a_list_keeps_lists_set_elsewhere() {
    let f = fixture();
    f.fake
        .set_custom_lists(MediaKind::Manga, &["Weekend reads", "Gifts"]);
    let mut e = engine(&f, true);
    e.cycle(now());
    // Put in "Gifts" on the web after the last sync.
    let mut entry = fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        1,
    );
    entry.custom_lists = vec!["Gifts".into()];
    f.fake.put_entry(entry);
    let op = ListEdit::Add {
        kind: MediaKind::Manga,
        media: RemoteId(10),
        list: "Weekend reads".into(),
    };
    let planned = e.plan_list(&op, OWNER, now()).unwrap();
    e.apply_list(&op, OWNER, &planned, now()).unwrap();
    assert_eq!(
        f.fake.writes(),
        [FakeWrite::SetEntryLists {
            kind: MediaKind::Manga,
            media: RemoteId(10),
            lists: vec!["Gifts".into(), "Weekend reads".into()],
        }]
    );
}

fn refuse_until_given_up(f: &Fixture, e: &mut Engine) {
    f.fake.refuse_updates(RemoteId(10), Error::NotFound);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read(20)).unwrap();
    for _ in 0..MAX_ATTEMPTS {
        e.cycle(now());
    }
    assert_eq!(e.cycle(now()).status.refused, 1);
}

#[test]
fn a_given_up_change_settles_once_the_tracker_matches_it() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    refuse_until_given_up(&f, &mut e);
    // The user sets it on the tracker by hand.
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        2,
    ));
    let report = e.cycle(now());
    assert_eq!((report.status.pending, report.status.refused), (0, 0));
    assert_eq!(f.store.outbox_dequeue(e.key(), 10).unwrap().len(), 0);
    assert_eq!(update_counts(&f), Vec::<u32>::new());
}

#[test]
fn asking_for_a_sync_gives_given_up_changes_another_try() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    refuse_until_given_up(&f, &mut e);
    f.fake.clear_refusals();
    e.cycle(now());
    assert_eq!(update_counts(&f), Vec::<u32>::new(), "not without the user");
    e.reset_session();
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [2]);
    assert_eq!((report.status.pending, report.status.refused), (0, 0));
}

#[test]
fn the_shared_session_follows_every_change_at_once() {
    let f = fixture();
    let mut e = engine(&f, true);
    let shared = crate::services::session::SharedSession::default();
    e.share_session(shared.clone());
    let open = |shared: &crate::services::session::SharedSession| shared.get(now()).is_some();
    assert!(!open(&shared));
    e.cycle(now());
    assert!(open(&shared), "opened during the pass");
    e.sign_out();
    assert!(!open(&shared), "a sign-out clears it at once");
    e.sign_in(&token());
    assert!(!open(&shared), "a new sign-in waits for its check");
    e.cycle(now());
    assert!(open(&shared));
    e.reset_session();
    assert!(!open(&shared), "a reset clears it");
    e.cycle(now());
    assert!(open(&shared));
    // The tracker refuses the token during a pass.
    f.fake.fail_next(Error::Unauthorized);
    e.cycle(now());
    assert!(!open(&shared), "a refused token clears it");
}
