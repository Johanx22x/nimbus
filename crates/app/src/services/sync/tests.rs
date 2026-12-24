// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
use crate::services::{
    activity::{self, Activity, Network, Problem, Reach, SyncActivity},
    session::{FakeSecrets, Fixed, Signed},
};

/// What the activity indicator makes of `status` while online and idle.
fn shown(status: &SyncStatus) -> Activity {
    activity::summarize(status, &SyncActivity::default(), Network::Online, &[])
}

fn quiet(status: &SyncStatus) -> bool {
    matches!(shown(status), Activity::Idle { .. })
}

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
        video: None,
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
        title_language: None,
        avatar: None,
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

/// An engine whose token is kept in `secrets`, which outlive it.
fn engine_with(f: &Fixture, secrets: &FakeSecrets) -> Engine {
    Engine::new(
        f.store.clone(),
        f.fake.clone(),
        Box::new(secrets.clone()),
        f.backups.clone(),
    )
}

/// Signs in with the fixture's token, as whoever the fake has signed in,
/// as the login screen does after it checked the account.
pub(crate) fn sign_in(f: &Fixture, e: &mut Engine) -> SignedIn {
    try_sign_in(f, e).expect("the sign-in is kept")
}

/// [`sign_in`], which may be refused.
fn try_sign_in(f: &Fixture, e: &mut Engine) -> Result<SignedIn, SignInRefused> {
    let viewer = f.fake.viewer(&token()).unwrap();
    e.sign_in(&token(), &viewer, now())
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

/// The account's picture is read with the account, when the session
/// opens (at start, after signing in again), and not on every pass.
#[test]
fn the_session_carries_the_accounts_picture_as_last_read() {
    let f = fixture();
    let picture = |path: &str| {
        let host = "img.example.test";
        tracker::ImageUrl::parse(&format!("https://{host}/{path}"), &[host])
    };
    let avatar = |e: &mut Engine| match e.cycle(now()).status.session {
        SessionState::SignedIn { avatar, .. } => avatar,
        other => panic!("not signed in: {other:?}"),
    };
    let mut e = engine(&f, true);
    assert_eq!(avatar(&mut e), None, "an account without one");
    let mut me = f.fake.viewer(&token()).unwrap();
    me.avatar = picture("avatar/a.png");
    f.fake.switch_account(me.clone());
    assert_eq!(avatar(&mut e), None, "an open session is not read again");
    let mut e = engine(&f, true);
    assert_eq!(avatar(&mut e), picture("avatar/a.png"), "read at start");
    me.avatar = picture("avatar/b.png");
    f.fake.switch_account(me.clone());
    let mut e = engine(&f, true);
    assert_eq!(avatar(&mut e), picture("avatar/b.png"), "a new one");
    me.avatar = None;
    f.fake.switch_account(me);
    let mut e = engine(&f, true);
    assert_eq!(avatar(&mut e), None, "taken away");
}

#[test]
fn a_pass_links_by_title_within_the_kind_and_mirrors_the_entry() {
    let f = fixture();
    let mut e = engine(&f, true);
    let report = e.cycle(now());
    assert!(report.links_changed);
    assert!(quiet(&report.status));
    assert_eq!(
        report.status.session,
        SessionState::SignedIn {
            name: "example-reader".into(),
            avatar: None,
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
    assert_eq!(
        shown(&report.status),
        Activity::Syncing {
            pending: 1,
            running: false
        }
    );
    assert!(report.retry_in.is_some(), "a transport error is retried");
    assert_eq!(report.reach, Reach::Unreachable, "offline is told apart");
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());

    f.fake.set_offline(false);
    let report = e.cycle(now());
    assert!(quiet(&report.status));
    assert_eq!(report.reach, Reach::Answered);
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
    assert_eq!(
        shown(&report.status),
        Activity::Error(Problem::SignInExpired)
    );
    assert_eq!(report.retry_in, None, "a refused token is not retried");
    assert_eq!(report.status.pending, 1);
}

#[test]
fn without_a_token_nothing_is_sent_and_the_sidebar_stays_quiet() {
    let f = fixture();
    let mut e = engine(&f, false);
    let report = e.cycle(now());
    assert_eq!(report.status.session, SessionState::SignedOut);
    assert!(quiet(&report.status));
    assert_eq!(f.fake.calls(), 0);
    assert_eq!(report.reach, Reach::NotTried);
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

/// "Lantern Atlas" on the tracker as `status` at `count`.
fn atlas_on_tracker(f: &Fixture, status: ListStatus, count: u32) {
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        status,
        count,
    ));
}

#[test]
fn progress_read_before_the_work_was_linked_reaches_the_tracker() {
    let f = fixture();
    // Planned, with no progress there: a catch-up, without asking.
    atlas_on_tracker(&f, ListStatus::Planning, 0);
    let mut e = engine(&f, true);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        assert!(!e.record_progress(*c, read(at)).unwrap(), "not linked yet");
    }
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [3]);
    assert_eq!(report.status.conflicts, []);
}

#[test]
fn progress_read_before_linking_over_a_lower_tracker_value_asks() {
    let f = fixture();
    // At 1 on the tracker, read to 3 here long ago.
    let mut e = engine(&f, true);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), Vec::<u32>::new(), "nothing was written");
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].device.progress, c[0].tracker.progress), (3, 1));
    // Linked all the same, and asked once: the next pass asks the same.
    assert!(f.store.link(atlas(&f), e.key()).unwrap().is_some());
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts.len(), 1);
    assert_eq!(update_counts(&f), Vec::<u32>::new());
    // Keeping this device sends the 3.
    assert!(e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap());
    e.cycle(now());
    assert_eq!(update_counts(&f), [3]);
}

#[test]
fn progress_read_before_linking_at_or_below_the_tracker_just_links() {
    let f = fixture();
    atlas_on_tracker(&f, ListStatus::Current, 3);
    let mut e = engine(&f, true);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(2)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    let report = e.cycle(now());
    assert_eq!(
        (update_counts(&f), report.status.conflicts),
        (vec![], vec![])
    );
    assert!(f.store.link(atlas(&f), e.key()).unwrap().is_some());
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
    atlas_on_tracker(&f, ListStatus::Planning, 0);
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
        title_language: None,
        avatar: None,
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
    assert_eq!(
        report.reach,
        Reach::Unreachable,
        "the lists were read, but the push could not reach the tracker"
    );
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
    assert_eq!(
        shown(&report.status),
        Activity::Error(Problem::SignInExpired)
    );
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
    assert_eq!(
        shown(&report.status),
        Activity::Syncing {
            pending: 1,
            running: false
        }
    );

    for _ in 1..MAX_ATTEMPTS {
        e.cycle(now());
    }
    let report = e.cycle(now());
    assert_eq!(report.status.pending, 0);
    assert_eq!(report.status.refused, 1);
    assert_eq!(shown(&report.status), Activity::Error(Problem::Refused(1)));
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
    sign_in(&f, &mut e);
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

/// The second account of the two-account tests.
const OTHER: UserId = UserId(8);

fn viewer(id: UserId, name: &str) -> Viewer {
    Viewer {
        id,
        name: name.into(),
        display_adult: None,
        title_language: None,
        avatar: None,
    }
}

/// Finished reading, at the real time: after a switch only chapters
/// finished since it count.
fn read_now() -> ChapterProgress {
    ChapterProgress {
        page: 20,
        completed: true,
        updated_at: Timestamp::from_system_time(now()),
    }
}

fn pushed_since(f: &Fixture, from: usize) -> Vec<EntryUpdate> {
    f.fake
        .writes()
        .into_iter()
        .skip(from)
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) => Some(u),
            _ => None,
        })
        .collect()
}

/// The first account reads the whole of "Lantern Atlas" (four chapters):
/// three reach its list, the fourth is still queued when it signs out.
/// Then the second account, whose list has the same work at 0, signs in.
/// Returns how many writes the tracker had before the switch.
fn switch_to_the_second_account(f: &Fixture, e: &mut Engine) -> usize {
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    e.cycle(now());
    assert_eq!(update_counts(f), [3], "the first account's own list");
    assert!(e.record_progress(chapters[3], read(20)).unwrap());
    assert_eq!(e.current_status().pending, 1);
    e.sign_out();
    assert_eq!(e.take_ended().map(|x| x.account_gone), Some(true));

    f.fake.switch_account(viewer(OTHER, "second-reader"));
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    let before = f.fake.writes().len();
    sign_in(f, e);
    before
}

#[test]
fn another_account_gets_nothing_of_the_last_ones() {
    let f = fixture();
    let mut e = engine(&f, true);
    let before = switch_to_the_second_account(&f, &mut e);
    let report = e.cycle(now());
    e.cycle(now());

    assert_eq!(
        report.status.session,
        SessionState::SignedIn {
            name: "second-reader".into(),
            avatar: None,
        }
    );
    assert_eq!(f.fake.writes().len(), before, "nothing was written to it");
    let list = f.fake.entries(MediaKind::Manga);
    assert_eq!(list.len(), 1, "no entry was created");
    assert_eq!(list[0].progress.count, 0, "its progress is its own");
    assert_eq!(list[0].status, ListStatus::Planning);
    assert_eq!(f.fake.entries(MediaKind::Anime), []);
    // The queued change is held for the first account, not sent.
    assert_eq!((report.status.pending, report.status.held), (0, 1));
    // The link is the second account's now: its entry, its state.
    let work = f.store.works(None).unwrap()[0].id;
    let link = f.store.link(work, e.key()).unwrap().unwrap();
    assert_eq!(
        (link.status, link.remote_progress),
        (Some(domain::tracker::ListStatus::Planning), Some(0))
    );
    assert_eq!(e.take_ended().map(|x| x.account_gone), Some(true));
    let remote = report.remote.unwrap();
    assert_eq!(remote.owner, Some(OTHER));
    assert_eq!(remote.entries.len(), 1);
}

#[test]
fn another_account_gets_only_what_it_reads_itself() {
    let f = fixture();
    let mut e = engine(&f, true);
    let before = switch_to_the_second_account(&f, &mut e);
    e.cycle(now());
    // It reads chapter 2 again: that much is its own reading, chapter 4
    // of the first account is not.
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(e.record_progress(chapters[1], read_now()).unwrap());
    let report = e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].progress.map(|p| p.count), Some(2));
    assert_eq!(pushed[0].status, None, "no status of the first account");
    assert_eq!((report.status.pending, report.status.held), (0, 1));
}

#[test]
fn the_first_account_back_gets_its_held_changes() {
    let f = fixture();
    let mut e = engine(&f, true);
    switch_to_the_second_account(&f, &mut e);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read_now()).unwrap();
    e.cycle(now());

    // The second account signs out, the first signs in again.
    e.sign_out();
    f.fake.switch_account(viewer(OWNER, "example-reader"));
    let before = f.fake.writes().len();
    sign_in(&f, &mut e);
    let report = e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].media, RemoteId(10));
    assert_eq!(
        pushed[0].progress.map(|p| p.count),
        Some(4),
        "its chapter 4"
    );
    let list = f.fake.entries(MediaKind::Manga);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].progress.count, 4);
    // Nothing of the second account's is pending for it either.
    assert_eq!((report.status.pending, report.status.held), (0, 0));
}

#[test]
fn a_refused_token_or_a_sign_out_ends_the_session_for_the_screens() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    assert_eq!(e.take_ended(), None, "the first account adopts the state");
    f.fake.fail_next(Error::Unauthorized);
    e.cycle(now());
    assert_eq!(
        e.take_ended(),
        Some(Ended {
            account_gone: false,
            adult: false
        })
    );
    e.sign_out();
    assert_eq!(
        e.take_ended(),
        Some(Ended {
            account_gone: true,
            adult: false
        })
    );
    assert_eq!(e.take_ended(), None);
}

#[test]
fn a_session_never_opened_in_this_run_may_have_shown_adult_works() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.sign_out();
    assert_eq!(e.take_ended().map(|x| x.adult), Some(true), "unknown");
}

#[test]
fn an_adult_work_in_the_lists_counts_whatever_the_setting() {
    let f = fixture();
    let mut adult = fake::entry(MediaKind::Anime, 13, "Night Shift", ListStatus::Current, 1);
    adult.media.is_adult = Some(true);
    f.fake.put_entry(adult);
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    assert_eq!(e.take_ended().map(|x| x.adult), Some(true));

    // Without one, a setting that says no means no.
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    assert_eq!(e.take_ended().map(|x| x.adult), Some(false));
}

#[test]
fn without_an_owner_on_record_no_session_opens() {
    let f = fixture();
    // The owner cannot be written; the sign-out note still reads.
    sql(
        &f,
        "CREATE TRIGGER no_owner BEFORE INSERT ON tracker_state
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    let shared = crate::services::session::SharedSession::default();
    let mut e = engine(&f, true);
    e.share_session(shared.clone());
    let report = e.cycle(now());
    assert_eq!(report.status.session, SessionState::Unverified);
    assert!(report.status.last_error.is_some());
    assert!(report.retry_in.is_some(), "tried again later");
    assert!(report.remote.is_none(), "no lists read");
    assert!(shared.get(now()).is_none(), "no session for the catalogue");
    let work = f.store.works(None).unwrap()[0].id;
    assert_eq!(f.store.link(work, e.key()).unwrap(), None, "nothing linked");
}

#[test]
fn a_pass_stops_if_the_state_changed_hands_under_its_session() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    // Another owner on record, behind the kept session's back.
    sql(
        &f,
        "UPDATE tracker_state SET owner = '99'; DELETE FROM tracker_links;",
    );
    let report = e.cycle(now());
    assert!(report.status.last_error.is_some());
    assert!(!report.links_changed);
    let work = f.store.works(None).unwrap()[0].id;
    assert_eq!(
        f.store.link(work, e.key()).unwrap(),
        None,
        "the session's lists are not linked into another account's state"
    );
}

#[test]
fn the_catch_up_after_a_switch_goes_to_the_new_account() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    sign_in(&f, &mut e);
    e.cycle(now());
    // Read by the second account before its list has the work.
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(
        !e.record_progress(chapters[1], read_now()).unwrap(),
        "unlinked"
    );
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    let before = f.fake.writes().len();
    let report = e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].progress.map(|p| p.count), Some(2));
    assert_eq!(report.status.held, 0);
}

#[test]
fn reading_right_after_a_sign_in_is_the_new_accounts_never_the_last_ones() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    sign_in(&f, &mut e);
    // The second account reads before any pass has run.
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read_now()).unwrap();
    assert_eq!(e.current_status().held, 0, "nothing queued for the first");

    // Its first pass sends it its own reading.
    let before = f.fake.writes().len();
    e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].progress.map(|p| p.count), Some(2));

    // The first account back gets nothing of it.
    e.sign_out();
    f.fake.switch_account(viewer(OWNER, "example-reader"));
    let before = f.fake.writes().len();
    sign_in(&f, &mut e);
    let report = e.cycle(now());
    assert_eq!(pushed_since(&f, before), Vec::<EntryUpdate>::new());
    assert_eq!(f.fake.entries(MediaKind::Manga)[0].progress.count, 1);
    assert_eq!((report.status.pending, report.status.held), (0, 0));
}

#[test]
fn reading_while_nobody_is_signed_in_goes_to_no_one() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        0,
    ));
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    sign_in(&f, &mut e);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    e.record_progress(chapters[1], read_now()).unwrap();
    e.cycle(now());
    e.sign_out();
    // Nobody is signed in: chapter 1 is read, and kept on the device only.
    assert!(!e.record_progress(chapters[0], read_now()).unwrap());
    let status = e.current_status();
    assert_eq!((status.pending, status.held), (0, 0));

    // The first account takes the state back: it gets neither that
    // chapter nor the second account's chapter 2.
    f.fake.switch_account(viewer(OWNER, "example-reader"));
    let before = f.fake.writes().len();
    sign_in(&f, &mut e);
    e.cycle(now());
    assert_eq!(pushed_since(&f, before), Vec::<EntryUpdate>::new());
    assert_eq!(f.fake.entries(MediaKind::Manga)[0].progress.count, 0);
}

#[test]
fn a_sign_in_whose_claim_fails_is_refused_and_keeps_nothing() {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(token());
    let mut e = engine_with(&f, &secrets);
    e.cycle(now());
    e.sign_out();
    let saves = secrets.state().saves;
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    sql(
        &f,
        "CREATE TRIGGER keep_owner BEFORE UPDATE OF owner ON tracker_state
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    assert_eq!(try_sign_in(&f, &mut e), Err(SignInRefused));
    assert_eq!(secrets.state().saves, saves, "no token kept");
    assert!(secrets.state().token.is_none());
    assert_eq!(
        e.signed_in_account().get(),
        Signed::Nobody,
        "still signed out"
    );
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(!e.record_progress(chapters[2], read_now()).unwrap());
    let status = e.current_status();
    assert_eq!((status.pending, status.held), (0, 0));
    // Still signed out: a pass opens no session.
    let before = f.fake.writes().len();
    e.cycle(now());
    assert_eq!(pushed_since(&f, before), Vec::<EntryUpdate>::new());
}

#[test]
fn after_a_sign_in_a_restart_queues_reading_for_the_account_whose_token_is_kept() {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(token());
    let mut e = engine_with(&f, &secrets);
    e.cycle(now());
    e.sign_out();
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    sign_in(&f, &mut e);
    assert!(secrets.state().token.is_some(), "the token kept");
    e.cycle(now());
    drop(e);

    // The next start: not known yet who is signed in, so the owner on
    // record counts, and that is the account whose token is kept.
    let mut e = engine_with(&f, &secrets);
    assert_eq!(e.signed_in_account().get(), Signed::OnRecord);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(e.record_progress(chapters[1], read_now()).unwrap());
    let before = f.fake.writes().len();
    let report = e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].progress.map(|p| p.count), Some(2));
    assert_eq!(report.status.held, 0, "nothing for the first account");
}

#[test]
fn a_crash_after_the_claim_and_before_the_token_is_kept_is_harmless() {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(token());
    let mut e = engine_with(&f, &secrets);
    e.cycle(now());
    e.sign_out();
    // The second account's sign-in claimed the state, then the app died
    // before the token was kept: no token, the sign-out still noted.
    f.store
        .claim_tracker(
            e.key(),
            &account_id(OTHER),
            Timestamp::from_system_time(now()),
        )
        .unwrap();
    drop(e);
    // The next start finds no token: nobody is signed in.
    let mut e = engine_with(&f, &secrets);
    e.cycle(now());
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(!e.record_progress(chapters[0], read_now()).unwrap());

    // The user signs in as the second account again.
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Planning,
        0,
    ));
    assert!(sign_in(&f, &mut e).kept);
    // Not linked for it yet: its first pass links the work and catches up.
    assert!(!e.record_progress(chapters[1], read_now()).unwrap());
    let before = f.fake.writes().len();
    let report = e.cycle(now());
    let pushed = pushed_since(&f, before);
    assert_eq!(pushed.len(), 1, "{pushed:?}");
    assert_eq!(pushed[0].progress.map(|p| p.count), Some(2));
    assert_eq!((report.status.pending, report.status.held), (0, 0));

    // The first account's list never moved.
    f.fake.switch_account(viewer(OWNER, "example-reader"));
    assert_eq!(f.fake.entries(MediaKind::Manga)[0].progress.count, 1);
}

#[test]
fn a_start_after_a_noted_sign_out_knows_nobody_is_signed_in() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    drop(e);
    let e = engine(&f, true);
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(!e.record_progress(chapters[3], read_now()).unwrap());
}

#[test]
fn a_sign_in_under_way_queues_nothing_until_the_worker_finishes_it() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let signed = e.signed_in_account();
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    // Asked for, not yet handled: a pass meanwhile does not undo it.
    let signing_in = signed.begin_sign_in();
    e.cycle(now());
    assert_eq!(signed.get(), Signed::SigningIn);
    assert!(!e.record_progress(chapters[1], read_now()).unwrap());
    sign_in(&f, &mut e);
    assert_eq!(signed.get(), Signed::SigningIn, "until the worker is done");
    drop(signing_in);
    assert_eq!(signed.get(), Signed::Account(account_id(OWNER)));
    assert!(e.record_progress(chapters[2], read_now()).unwrap());
}

#[test]
fn a_restart_after_a_sign_out_queues_nothing_before_any_pass() {
    let f = fixture();
    let secrets = FakeSecrets::default();
    secrets.state().token = Some(token());
    let mut e = engine_with(&f, &secrets);
    e.cycle(now());
    e.sign_out();
    assert!(!f.store.signed_out(e.key()).unwrap(), "the note is done");
    drop(e);

    let e = engine_with(&f, &secrets);
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(!e.record_progress(chapters[1], read_now()).unwrap());
    assert_eq!(e.current_status().pending, 0);
}

#[test]
fn a_restart_while_signed_in_queues_for_that_account_before_any_pass() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    drop(e);

    let e = engine(&f, true);
    assert_eq!(e.signed_in_account().get(), Signed::OnRecord);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(e.record_progress(chapters[1], read_now()).unwrap());
    let status = e.current_status();
    assert_eq!((status.pending, status.held), (1, 0));
}

#[test]
fn a_restart_after_a_refused_token_queues_nothing_before_any_pass() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    f.fake.fail_next(Error::Unauthorized);
    e.cycle(now());
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    drop(e);

    let e = engine(&f, true);
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(!e.record_progress(chapters[1], read_now()).unwrap());
}

/// Whether the database says a session is open, as the next start reads.
fn session_open(f: &Fixture, e: &Engine) -> bool {
    f.store.tracker_session_open(e.key()).unwrap()
}

#[test]
fn a_token_that_ran_out_while_the_app_was_closed_closes_the_session() {
    let f = fixture();
    let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    let start = || {
        Engine::new(
            f.store.clone(),
            f.fake.clone(),
            Box::new(Fixed(Some(expiring_token()))),
            f.backups.clone(),
        )
    };
    let mut e = start();
    e.cycle(at(1_700_000_100 - 60));
    assert!(session_open(&f, &e));
    drop(e);

    // The next start, after the token ran out.
    let mut e = start();
    assert_eq!(e.signed_in_account().get(), Signed::OnRecord);
    let report = e.cycle(at(1_700_000_100 + 1));
    assert_eq!(report.status.session, SessionState::Expired);
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    assert!(!session_open(&f, &e));
    drop(e);
    assert_eq!(start().signed_in_account().get(), Signed::Nobody);
}

#[test]
fn a_kept_session_whose_token_runs_out_closes_the_session() {
    let f = fixture();
    let mut e = Engine::new(
        f.store.clone(),
        f.fake.clone(),
        Box::new(Fixed(Some(expiring_token()))),
        f.backups.clone(),
    );
    let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
    e.cycle(at(1_700_000_100 - 60));
    assert!(session_open(&f, &e));
    let calls = f.fake.calls();
    e.cycle(at(1_700_000_100 + 1));
    assert_eq!(
        f.fake.calls(),
        calls,
        "the kept session ran out, not a new one"
    );
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    assert!(!session_open(&f, &e));
}

#[test]
fn a_token_the_tracker_refuses_as_the_session_opens_closes_the_session() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    assert!(session_open(&f, &e));
    // The next pass opens a new session, and the tracker refuses it.
    e.reset_session();
    f.fake.fail_next(Error::Unauthorized);
    let report = e.cycle(now());
    assert_eq!(report.status.session, SessionState::Expired);
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    assert!(!session_open(&f, &e));
}

#[test]
fn a_sign_out_whose_note_cannot_be_written_still_closes_the_session() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    assert!(session_open(&f, &e));
    sql(
        &f,
        "CREATE TRIGGER keep_notes BEFORE UPDATE OF signed_out ON tracker_state
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    );
    e.sign_out();
    assert!(
        !f.store.signed_out(e.key()).unwrap(),
        "the note was not written"
    );
    assert_eq!(e.signed_in_account().get(), Signed::Nobody);
    assert!(!session_open(&f, &e));
}

/// "Lantern Atlas" linked at 1, read to 3 here, and reset to 0 on the
/// tracker meanwhile (ADR 0016): both changed the progress, one down.
pub(crate) fn reset_while_reading(f: &Fixture, e: &mut Engine) {
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Repeating,
        0,
    ));
}

pub(crate) fn atlas(f: &Fixture) -> WorkId {
    f.store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.title == "Lantern Atlas")
        .unwrap()
        .id
}

#[test]
fn a_reset_on_the_tracker_against_reading_here_waits_for_the_user() {
    let f = fixture();
    let mut e = engine(&f, true);
    reset_while_reading(&f, &mut e);
    let report = e.cycle(now());
    e.cycle(now());
    assert_eq!(update_counts(&f), Vec::<u32>::new(), "nothing was sent");
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0].work, atlas(&f));
    assert_eq!((c[0].device.progress, c[0].tracker.progress), (3, 0));
    assert_eq!(c[0].base.progress, 1);
    assert!(
        c[0].progress && !c[0].status,
        "the status followed the tracker"
    );
    assert!(c[0].device.changed_at.is_some());
    // Held, not dropped.
    assert_eq!(report.status.pending, 1);
    // The link keeps the base the conflict was found against.
    let link = f.store.link(atlas(&f), e.key()).unwrap().unwrap();
    assert_eq!(link.remote_progress, Some(1));
}

#[test]
fn a_waiting_conflict_outlives_a_restart() {
    let f = fixture();
    let mut e = engine(&f, true);
    reset_while_reading(&f, &mut e);
    e.cycle(now());
    drop(e);
    // A new run, before any pass or any call to the tracker.
    let calls = f.fake.calls();
    let e = engine(&f, true);
    assert_eq!(e.current_status().conflicts.len(), 1);
    assert_eq!(f.fake.calls(), calls);
}

#[test]
fn keeping_this_device_sends_its_progress() {
    let f = fixture();
    let mut e = engine(&f, true);
    reset_while_reading(&f, &mut e);
    e.cycle(now());
    assert!(e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap());
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [3]);
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
    assert_eq!(f.fake.entries(MediaKind::Manga)[0].progress.count, 3);
}

#[test]
fn keeping_the_tracker_drops_the_held_change() {
    let f = fixture();
    let mut e = engine(&f, true);
    reset_while_reading(&f, &mut e);
    e.cycle(now());
    assert!(e.resolve_conflict(atlas(&f), Keep::Tracker, now()).unwrap());
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), Vec::<u32>::new());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
    let link = f.store.link(atlas(&f), e.key()).unwrap().unwrap();
    assert_eq!(link.remote_progress, Some(0));
    assert!(
        !e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap(),
        "nothing left to settle"
    );
}

#[test]
fn two_statuses_chosen_on_both_sides_wait_for_the_user() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    f.store
        .outbox_enqueue(
            atlas(&f),
            e.key(),
            ProgressUpdate {
                chapters: 1,
                volumes: None,
                status: Some(domain::tracker::ListStatus::Paused),
            },
            Timestamp::from_system_time(now()),
        )
        .unwrap();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Dropped,
        1,
    ));
    let report = e.cycle(now());
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1);
    assert!(c[0].status && !c[0].progress);
    assert_eq!(
        (c[0].device.status, c[0].tracker.status),
        (
            domain::tracker::ListStatus::Paused,
            domain::tracker::ListStatus::Dropped
        )
    );
}

#[test]
fn progress_raised_on_both_sides_goes_up_without_asking() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(4)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        2,
    ));
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(update_counts(&f), [4]);
}

#[test]
fn another_accounts_conflicts_are_never_shown_or_settled() {
    let f = fixture();
    let mut e = engine(&f, true);
    reset_while_reading(&f, &mut e);
    assert_eq!(e.cycle(now()).status.conflicts.len(), 1);
    e.sign_out();
    assert_eq!(e.current_status().conflicts, [], "nobody is signed in");
    f.fake.switch_account(viewer(OTHER, "second-reader"));
    sign_in(&f, &mut e);
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    assert!(!e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap());
    // The first account back finds it waiting.
    e.sign_out();
    f.fake.switch_account(viewer(OWNER, "example-reader"));
    sign_in(&f, &mut e);
    assert_eq!(e.current_status().conflicts.len(), 1);
}

/// One pass keeps the lists: a later run shows them before it asks the
/// tracker anything (ADR 0016).
#[test]
fn a_new_run_shows_the_lists_last_seen_without_calling_the_tracker() {
    let f = fixture();
    let mut cover = fake::entry(MediaKind::Anime, 12, "Kite Season", ListStatus::Current, 3);
    cover.cover = tracker::ImageUrl::parse(
        &format!("https://{}/cover/12.jpg", fake::IMAGE_HOST),
        &[fake::IMAGE_HOST],
    );
    f.fake.put_entry(cover.clone());
    engine(&f, true).cycle(now());
    let calls = f.fake.calls();
    let mut e = engine(&f, true);
    let lists = e.warm_start().expect("the lists last seen");
    assert_eq!(f.fake.calls(), calls, "no call to the tracker");
    assert_eq!(lists.owner, Some(OWNER));
    assert_eq!(lists.entries.len(), 3);
    let kite = lists
        .entries
        .iter()
        .find(|x| x.media.id == RemoteId(12))
        .expect("the tracker-only work");
    assert_eq!(kite.cover, cover.cover);
    assert_eq!(lists.custom_lists[&MediaKind::Manga], ["Weekend reads"]);
    // The pass replaces them, and keeps the session.
    let report = e.cycle(now());
    assert!(report.remote.is_some());
    assert_eq!(e.take_ended(), None);
}

#[test]
fn signing_out_forgets_the_lists_last_seen() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.sign_out();
    assert!(engine(&f, true).warm_start().is_none());
    // Gone from the database, not only hidden: the owner on record
    // back finds nothing either.
    f.store
        .claim_tracker(
            e.key(),
            &account_id(UserId(7)),
            Timestamp::from_system_time(now()),
        )
        .unwrap();
    assert_eq!(f.store.remote_lists(e.key()).unwrap(), None);
}

#[test]
fn a_start_shows_no_lists_once_a_sign_out_is_noted() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    assert!(engine(&f, true).warm_start().is_some());
    // Noted as signed out, with the lists still stored (a crash between
    // the two writes, say): they are not shown.
    f.store.set_signed_out(e.key(), true).unwrap();
    assert!(f.store.remote_lists(e.key()).unwrap().is_some());
    assert!(engine(&f, true).warm_start().is_none());
    // Nor without an account on record.
    let g = fixture();
    assert!(engine(&g, true).warm_start().is_none());
}

#[test]
fn the_base_comes_from_the_lists_last_seen_before_the_link() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    // The link mirrors something older than the lists the pass kept.
    let mut link = f.store.link(atlas(&f), e.key()).unwrap().unwrap();
    link.status = Some(domain::tracker::ListStatus::Paused);
    f.store.set_link(link).unwrap();
    f.store
        .outbox_enqueue(
            atlas(&f),
            e.key(),
            ProgressUpdate {
                chapters: 1,
                volumes: None,
                status: Some(domain::tracker::ListStatus::Dropped),
            },
            Timestamp::from_system_time(now()),
        )
        .unwrap();
    let report = e.cycle(now());
    // Against the lists (Current) only this device changed the status;
    // against the link (Paused) both would have, and it would ask.
    assert_eq!(report.status.conflicts, []);
    assert!(
        f.fake
            .entries(MediaKind::Manga)
            .iter()
            .any(|x| x.media.id == RemoteId(10) && x.status == ListStatus::Dropped)
    );
}

#[test]
fn another_account_never_starts_with_the_last_ones_lists() {
    let f = fixture();
    let mut e = engine(&f, true);
    switch_to_the_second_account(&f, &mut e);
    assert!(
        engine(&f, true).warm_start().is_none(),
        "the first account's lists went with the switch"
    );
    e.cycle(now());
    let lists = engine(&f, true).warm_start().unwrap();
    assert_eq!(lists.owner, Some(OTHER));
    assert_eq!(lists.entries.len(), 1);
}

#[test]
fn lists_shown_at_start_go_when_no_session_opens() {
    let f = fixture();
    engine(&f, true).cycle(now());
    // The token is gone from the secret store.
    let mut e = engine(&f, false);
    assert!(e.warm_start().is_some());
    e.cycle(now());
    assert_eq!(e.take_ended().map(|x| x.account_gone), Some(true));
}

/// An add of the fixture's anime 40, which no list holds, for `owner`.
pub(crate) fn add_of(owner: UserId, status: ListStatus) -> ListAdd {
    ListAdd {
        media: fake::entry(MediaKind::Anime, 40, "Paper Harbour", status, 0).media,
        status,
        cover: None,
        banner: None,
        owner,
    }
}

fn shown_status(snap: &RemoteSnapshot, id: u64) -> Option<ListStatus> {
    snap.entries
        .iter()
        .find(|e| e.media.kind == MediaKind::Anime && e.media.id == RemoteId(id))
        .map(|e| e.status)
}

fn add_rows(f: &Fixture, e: &Engine) -> Vec<domain::outbox::OutboxEntry> {
    f.store
        .outbox_dequeue(e.key(), 10)
        .unwrap()
        .into_iter()
        .filter(|o| o.adds)
        .collect()
}

#[test]
fn an_add_queues_one_planning_change_for_the_account_and_shows_at_once() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    let writes = f.fake.writes().len();

    let snap = e
        .queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    assert_eq!(shown_status(&snap, 40), Some(ListStatus::Planning));
    // Asked again, as a double click does: still one change.
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    let rows = add_rows(&f, &e);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].target,
        OutboxTarget::Remote {
            kind: domain::library::MediaKind::Anime,
            id: domain::tracker::RemoteId::new("40").unwrap(),
        }
    );
    assert_eq!(
        rows[0].update.status,
        Some(domain::tracker::ListStatus::Planning)
    );
    assert_eq!(f.store.outbox_held(e.key()).unwrap(), 0);
    assert_eq!(e.current_status().pending, 1);
    assert_eq!(
        f.fake.writes().len(),
        writes,
        "nothing is sent before a pass"
    );

    let report = e.cycle(now());
    let snap = report.remote.unwrap();
    assert_eq!(shown_status(&snap, 40), Some(ListStatus::Planning));
    let entry = snap
        .entries
        .iter()
        .find(|x| x.media.id == RemoteId(40))
        .unwrap();
    assert!(entry.entry_id.is_some(), "the tracker's own entry now");
    assert_eq!(
        f.fake.writes()[writes..],
        [FakeWrite::UpdateEntry(EntryUpdate {
            entry: None,
            kind: MediaKind::Anime,
            media: RemoteId(40),
            status: Some(ListStatus::Planning),
            progress: Some(Progress::default()),
        })]
    );
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(report.refused_adds.len(), 0);
}

#[test]
fn an_add_offline_waits_in_the_outbox_and_is_sent_when_the_tracker_answers() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    f.fake.set_offline(true);
    let snap = e
        .queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    assert_eq!(shown_status(&snap, 40), Some(ListStatus::Planning));
    let report = e.cycle(now());
    assert!(report.retry_in.is_some(), "tried again later");
    assert_eq!(add_rows(&f, &e).len(), 1);
    assert_eq!(
        add_rows(&f, &e)[0].attempts,
        0,
        "a failure that passes is no try"
    );
    assert_eq!(
        shown_status(&e.shown(), 40),
        Some(ListStatus::Planning),
        "still shown"
    );

    // The lists come but the write does not: still queued and shown.
    f.fake.set_offline(false);
    f.fake
        .refuse_updates(RemoteId(40), Error::Transport("connection reset".into()));
    let report = e.cycle(now());
    assert!(report.retry_in.is_some());
    assert_eq!(
        shown_status(&report.remote.unwrap(), 40),
        Some(ListStatus::Planning)
    );
    assert_eq!(add_rows(&f, &e).len(), 1);

    f.fake.clear_refusals();
    let report = e.cycle(now());
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(
        f.fake
            .entries(MediaKind::Anime)
            .iter()
            .find(|x| x.media.id == RemoteId(40))
            .map(|x| x.status),
        Some(ListStatus::Planning)
    );
    assert_eq!(report.refused_adds.len(), 0);
}

#[test]
fn an_add_the_tracker_refuses_comes_off_the_lists_and_is_not_tried_again() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    f.fake.refuse_updates(
        RemoteId(40),
        Error::Server {
            status: 400,
            message: "refused".into(),
        },
    );
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    let report = e.cycle(now());
    assert_eq!(report.refused_adds.len(), 1);
    assert_eq!(
        report.refused_adds[0].key,
        WorkKey {
            kind: MediaKind::Anime,
            id: RemoteId(40)
        }
    );
    assert_eq!(shown_status(&report.remote.unwrap(), 40), None);
    assert_eq!(add_rows(&f, &e).len(), 0, "taken back, not kept");
    assert_eq!(e.current_status().refused, 0);
    // The other lists are untouched.
    assert_eq!(shown_status(&e.shown(), 12), Some(ListStatus::Current));
}

#[test]
fn an_add_never_changes_an_entry_the_tracker_already_has() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    let writes = f.fake.writes().len();
    // Kite Season is being watched: adding it to Planning leaves it so.
    let mut add = add_of(OWNER, ListStatus::Planning);
    add.media.id = RemoteId(12);
    let snap = e.queue_add(&add, now()).unwrap();
    assert_eq!(shown_status(&snap, 12), Some(ListStatus::Current));
    e.cycle(now());
    assert_eq!(f.fake.writes().len(), writes);
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(shown_status(&e.shown(), 12), Some(ListStatus::Current));
}

#[test]
fn an_add_needs_the_account_whose_lists_were_shown() {
    let f = fixture();
    // Signed out.
    let mut e = engine(&f, false);
    e.cycle(now());
    assert_eq!(
        e.queue_add(&add_of(OWNER, ListStatus::Planning), now()),
        Err(AddError::SignedOut)
    );
    // Signed in as someone else than the lists shown.
    let mut e = engine(&f, true);
    e.cycle(now());
    assert_eq!(
        e.queue_add(&add_of(UserId(99), ListStatus::Planning), now()),
        Err(AddError::WrongAccount)
    );
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(shown_status(&e.shown(), 40), None);
}

#[test]
fn an_add_of_a_work_not_known_to_be_safe_is_refused_without_adult_works() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let mut add = add_of(OWNER, ListStatus::Planning);
    for adult in [None, Some(true)] {
        add.media.is_adult = adult;
        assert_eq!(e.queue_add(&add, now()), Err(AddError::Hidden));
    }
    assert_eq!(add_rows(&f, &e).len(), 0);
}

#[test]
fn a_session_that_ends_takes_its_shown_adds_and_keeps_their_changes() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    f.fake.set_offline(true);
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    e.sign_out();
    assert_eq!(shown_status(&e.shown(), 40), None);
    // Kept for the account, which gets it when it signs in again.
    assert_eq!(f.store.outbox_dequeue(e.key(), 10).unwrap().len(), 1);
}

#[test]
fn an_add_whose_answer_cannot_be_read_stays_queued_and_is_checked_again() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    f.fake
        .refuse_updates(RemoteId(40), Error::Decode("garbled answer".into()));
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    let report = e.cycle(now());
    assert_eq!(report.refused_adds.len(), 0, "not a refusal");
    assert!(report.retry_in.is_some(), "tried again soon");
    let rows = add_rows(&f, &e);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attempts, 1);
    assert_eq!(shown_status(&e.shown(), 40), Some(ListStatus::Planning));
    // The write had happened after all: the next fresh read settles it.
    f.fake.clear_refusals();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        40,
        "Paper Harbour",
        ListStatus::Planning,
        0,
    ));
    let writes = f.fake.writes().len();
    let report = e.cycle(now());
    assert_eq!(f.fake.writes().len(), writes, "nothing written twice");
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(report.refused_adds.len(), 0);
    assert_eq!(shown_status(&e.shown(), 40), Some(ListStatus::Planning));
}

#[test]
fn an_add_that_keeps_failing_unclearly_is_taken_back_after_its_tries() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    f.fake
        .refuse_updates(RemoteId(40), Error::Decode("garbled answer".into()));
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    for _ in 1..MAX_ATTEMPTS {
        assert_eq!(e.cycle(now()).refused_adds.len(), 0);
    }
    let report = e.cycle(now());
    assert_eq!(report.refused_adds.len(), 1);
    assert_eq!(add_rows(&f, &e).len(), 0);
    assert_eq!(shown_status(&e.shown(), 40), None);
}

#[test]
fn a_sent_add_removed_on_the_site_does_not_come_back() {
    let f = fixture();
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).remote.is_some());
    e.queue_add(&add_of(OWNER, ListStatus::Planning), now())
        .unwrap();
    e.cycle(now());
    assert_eq!(shown_status(&e.shown(), 40), Some(ListStatus::Planning));
    // Removed on the site: the next lists have no entry for it.
    f.fake.remove_entry(MediaKind::Anime, RemoteId(40));
    let report = e.cycle(now());
    assert_eq!(shown_status(&report.remote.unwrap(), 40), None, "no ghost");
    assert_eq!(shown_status(&e.shown(), 40), None);
}

/// "Lantern Atlas" read to 3 here and sent, then reset to 0 on the
/// tracker (a rewatch), and the user kept the tracker's reset.
fn kept_reset(f: &Fixture, e: &mut Engine) -> Vec<ChapterId> {
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    e.cycle(now());
    assert_eq!(update_counts(f), [3]);
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Repeating,
        0,
    ));
    // Nothing is queued here, and still the reset asks: sending this
    // device's 3 later would undo it.
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts.len(), 1, "{:?}", report.status);
    assert_eq!(report.status.conflicts[0].device.progress, 3);
    assert!(e.resolve_conflict(atlas(f), Keep::Tracker, now()).unwrap());
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    chapters
}

#[test]
fn a_kept_reset_is_followed_as_a_rewatch() {
    let f = fixture();
    let mut e = engine(&f, true);
    let chapters = kept_reset(&f, &mut e);
    assert_eq!(
        f.store.rewatches(e.key()).unwrap().get(&atlas(&f)),
        Some(&3)
    );
    // Chapter 1 again: 1 goes, never the old 3, and nothing asks.
    e.record_progress(chapters[0], read(50)).unwrap();
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [3, 1]);
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
    e.record_progress(chapters[1], read(51)).unwrap();
    e.cycle(now());
    assert_eq!(update_counts(&f), [3, 1, 2]);
    // Nothing more goes on its own.
    e.cycle(now());
    assert_eq!(update_counts(&f), [3, 1, 2]);
}

#[test]
fn a_rewatch_ends_once_the_tracker_is_back_where_this_device_was() {
    let f = fixture();
    let mut e = engine(&f, true);
    let chapters = kept_reset(&f, &mut e);
    // Chapter 4, past the old highest: it goes, without a question.
    e.record_progress(chapters[3], read(60)).unwrap();
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), [3, 4]);
    assert_eq!(report.status.conflicts, []);
    assert_eq!(f.store.rewatches(e.key()).unwrap().get(&atlas(&f)), None);
}

#[test]
fn a_reset_on_the_tracker_with_nothing_read_here_is_followed() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    e.cycle(now());
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Repeating,
        0,
    ));
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    let link = f.store.link(atlas(&f), e.key()).unwrap().unwrap();
    assert_eq!(link.remote_progress, Some(0));
}

#[test]
fn a_write_whose_answer_was_lost_is_not_taken_for_a_change_on_the_tracker() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let status = |s| ProgressUpdate {
        chapters: 1,
        volumes: None,
        status: Some(s),
    };
    f.store
        .outbox_enqueue(
            atlas(&f),
            e.key(),
            status(domain::tracker::ListStatus::Completed),
            Timestamp::from_system_time(now()),
        )
        .unwrap();
    // Written, but the answer never came back.
    f.fake.lose_next_answer(Error::Decode("cut off".into()));
    let report = e.cycle(now());
    // Read once more, the write is seen to have landed.
    assert_eq!(report.status.pending, 0);
    let has = |s: ListStatus| {
        f.fake
            .entries(MediaKind::Manga)
            .iter()
            .any(|x| x.media.id == RemoteId(10) && x.status == s)
    };
    assert!(has(ListStatus::Completed));
    // A later change here goes without asking: the tracker's Completed
    // was this device's own.
    f.store
        .outbox_enqueue(
            atlas(&f),
            e.key(),
            status(domain::tracker::ListStatus::Paused),
            Timestamp::from_system_time(now() + Duration::from_secs(1)),
        )
        .unwrap();
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    assert!(has(ListStatus::Paused));
    assert_eq!(report.status.pending, 0);
}

/// "Lantern Atlas" read to 3 here while removed from the tracker.
pub(crate) fn removed_while_reading(f: &Fixture, e: &mut Engine) {
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    f.fake.remove_entry(MediaKind::Manga, RemoteId(10));
    let report = e.cycle(now());
    assert_eq!(
        f.fake.writes(),
        Vec::<FakeWrite>::new(),
        "nothing was added back"
    );
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1, "{:?}", report.status);
    assert!(c[0].removed);
    assert_eq!(c[0].device.progress, 3);
    assert_eq!(report.status.pending, 1, "held");
}

#[test]
fn keeping_a_removal_unlinks_the_work() {
    let f = fixture();
    let mut e = engine(&f, true);
    removed_while_reading(&f, &mut e);
    assert!(e.resolve_conflict(atlas(&f), Keep::Tracker, now()).unwrap());
    let report = e.cycle(now());
    assert_eq!(f.fake.writes(), Vec::<FakeWrite>::new());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
    assert_eq!(f.store.link(atlas(&f), e.key()).unwrap(), None);
}

#[test]
fn keeping_this_device_adds_a_removed_entry_back() {
    let f = fixture();
    let mut e = engine(&f, true);
    removed_while_reading(&f, &mut e);
    assert!(e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap());
    let report = e.cycle(now());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(update_counts(&f), [3]);
    let back = f.fake.entries(MediaKind::Manga);
    assert!(
        back.iter()
            .any(|x| x.media.id == RemoteId(10) && x.progress.count == 3)
    );
}

/// A pass keeps the tracker's cover of each linked entry with its link,
/// so it stays once the entry leaves the lists, and follows a new cover.
#[test]
fn a_pass_keeps_the_entrys_cover_with_the_link() {
    let f = fixture();
    let host = "img.example.test";
    let url = |path: &str| tracker::ImageUrl::parse(&format!("https://{host}/{path}"), &[host]);
    let mut lantern = fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        1,
    );
    lantern.cover = url("cover/10.png");
    f.fake.put_entry(lantern.clone());
    let mut e = engine(&f, true);
    assert!(e.cycle(now()).links_changed);
    let work = f.store.works(None).unwrap()[0].id;
    let key = e.key().clone();
    let kept = |f: &Fixture| f.store.link_covers(&key).unwrap();
    assert_eq!(kept(&f), [(work, format!("https://{host}/cover/10.png"))]);
    assert!(!e.cycle(now()).links_changed, "the same cover: no change");

    lantern.cover = url("cover/10b.png");
    f.fake.put_entry(lantern);
    assert!(e.cycle(now()).links_changed, "a new cover");
    assert_eq!(kept(&f), [(work, format!("https://{host}/cover/10b.png"))]);

    f.fake.remove_entry(MediaKind::Manga, RemoteId(10));
    e.cycle(now());
    assert_eq!(
        kept(&f),
        [(work, format!("https://{host}/cover/10b.png"))],
        "kept once the entry leaves the lists"
    );
}

/// An entry listed with no cover leaves the cover a page kept with the
/// link: a pass does not clear it for the next visit to write again.
#[test]
fn a_pass_leaves_a_page_cover_when_the_list_has_none() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let work = atlas(&f);
    let key = e.key().clone();
    let page = "https://img.example.test/page/10.jpg".to_owned();
    f.store
        .set_link_covers(
            &key,
            vec![(
                work,
                convert::to_domain_remote(RemoteId(10)),
                Some(page.clone()),
            )],
        )
        .unwrap();
    assert!(!e.cycle(now()).links_changed);
    assert_eq!(f.store.link_covers(&key).unwrap(), [(work, page)]);
}

/// A work the user unlinked stays unlinked: the next pass does not link
/// it again by its title. Linking it again by hand lifts that, so a
/// later unlink that was not the user's lets title matching link it.
#[test]
fn a_work_the_user_unlinked_is_not_linked_again_by_title() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        1,
    ));
    let mut e = engine(&f, true);
    e.cycle(now());
    let key = e.key().clone();
    let work = f.store.works(None).unwrap()[0].id;
    let linked = |f: &Fixture| f.store.link(work, &key).unwrap().map(|l| l.remote_id);
    assert_eq!(linked(&f), Some(convert::to_domain_remote(RemoteId(10))));

    assert!(f.store.unlink_by_user(work, &key).unwrap());
    e.cycle(now());
    assert_eq!(linked(&f), None, "the user's unlink sticks");
    e.cycle(now());
    assert_eq!(linked(&f), None, "and keeps sticking");

    f.store
        .set_link(TrackerLink {
            work,
            tracker: key.clone(),
            remote_id: convert::to_domain_remote(RemoteId(10)),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
    assert!(f.store.auto_link_off(&key).unwrap().is_empty(), "lifted");
    assert!(f.store.remove_link(work, &key).unwrap());
    e.cycle(now());
    assert_eq!(
        linked(&f),
        Some(convert::to_domain_remote(RemoteId(10))),
        "title matching links it again"
    );
}

/// The progress counts written to the tracker's entry `id`.
fn counts_sent_to(f: &Fixture, id: u64) -> Vec<u32> {
    f.fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::UpdateEntry(u) if u.media == RemoteId(id) => u.progress.map(|p| p.count),
            _ => None,
        })
        .collect()
}

/// "Lantern Atlas" linked to entry 10 and read to 3 here, with the
/// update still queued; then the user moves its link to entry 20, which
/// the tracker has as `status` at `count`, as settling a download's link
/// conflict does (`LinkChoice::Picked`).
fn relinked_with_reading_queued(f: &Fixture, e: &mut Engine, status: ListStatus, count: u32) {
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        20,
        "Lantern Atlas Side Story",
        status,
        count,
    ));
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    assert_eq!(f.store.outbox_dequeue(e.key(), 10).unwrap().len(), 1);
    f.store
        .set_link(TrackerLink {
            work: atlas(f),
            tracker: e.key().clone(),
            remote_id: convert::to_domain_remote(RemoteId(20)),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
}

/// A change queued for the entry a work was linked to never goes to the
/// entry the user moved the link to (ADR 0016, linking): over an entry
/// with some progress, reading above it is asked about.
#[test]
fn a_relinked_work_asks_before_its_reading_goes_to_the_new_entry() {
    let f = fixture();
    let mut e = engine(&f, true);
    relinked_with_reading_queued(&f, &mut e, ListStatus::Current, 1);
    let report = e.cycle(now());
    assert_eq!(counts_sent_to(&f, 20), Vec::<u32>::new(), "nothing sent");
    assert_eq!(counts_sent_to(&f, 10), Vec::<u32>::new());
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].device.progress, c[0].tracker.progress), (3, 1));
    // Keeping this device sends the 3, to the new entry.
    assert!(e.resolve_conflict(atlas(&f), Keep::Device, now()).unwrap());
    e.cycle(now());
    assert_eq!(counts_sent_to(&f, 20), [3]);
}

/// Over an entry that is planned with no progress, the relinked work
/// catches up by itself, as a work linked by its title does.
#[test]
fn a_relinked_work_catches_up_an_untouched_planned_entry() {
    let f = fixture();
    let mut e = engine(&f, true);
    relinked_with_reading_queued(&f, &mut e, ListStatus::Planning, 0);
    let report = e.cycle(now());
    assert_eq!(counts_sent_to(&f, 20), [3]);
    assert_eq!(counts_sent_to(&f, 10), Vec::<u32>::new());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
}

/// A planned entry that has some progress is not untouched: reading
/// above it is asked about, never caught up by itself.
#[test]
fn a_relinked_work_asks_over_a_planned_entry_with_progress() {
    let f = fixture();
    let mut e = engine(&f, true);
    relinked_with_reading_queued(&f, &mut e, ListStatus::Planning, 1);
    let report = e.cycle(now());
    assert_eq!(counts_sent_to(&f, 20), Vec::<u32>::new(), "nothing sent");
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].device.progress, c[0].tracker.progress), (3, 1));
}

/// At or below the new entry's progress the work is only linked.
#[test]
fn a_relinked_work_at_or_below_the_new_entry_is_only_linked() {
    let f = fixture();
    let mut e = engine(&f, true);
    relinked_with_reading_queued(&f, &mut e, ListStatus::Current, 3);
    let report = e.cycle(now());
    assert_eq!(update_counts(&f), Vec::<u32>::new());
    assert_eq!(report.status.conflicts, []);
    assert_eq!(report.status.pending, 0);
    let link = f.store.link(atlas(&f), e.key()).unwrap().unwrap();
    assert_eq!(link.remote_progress, Some(3), "mirrors the new entry");
}

/// Reading between the relink and the next pass is queued for the new
/// link, which mirrors nothing yet: it is asked about all the same, never
/// sent because the lists last seen held the new entry.
#[test]
fn reading_right_after_a_relink_is_asked_about_too() {
    let f = fixture();
    let mut e = engine(&f, true);
    relinked_with_reading_queued(&f, &mut e, ListStatus::Current, 1);
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    assert!(e.record_progress(chapters[3], read(40)).unwrap(), "queued");
    let report = e.cycle(now());
    assert_eq!(counts_sent_to(&f, 20), Vec::<u32>::new(), "nothing sent");
    let c = &report.status.conflicts;
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!((c[0].device.progress, c[0].tracker.progress), (4, 1));
}

/// The user moves "Lantern Atlas" to entry 20 while a pass is sending its
/// reading to entry 10: the pass, which read the links before, must not
/// put the link back on entry 10 as it mirrors the lists.
#[test]
fn a_pass_in_flight_keeps_a_link_the_user_moved_meanwhile() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    let (store, key, work) = (f.store.clone(), e.key().clone(), atlas(&f));
    f.fake.before_next_update(move || {
        store
            .set_link(TrackerLink {
                work,
                tracker: key,
                remote_id: convert::to_domain_remote(RemoteId(20)),
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            })
            .unwrap();
    });
    e.cycle(now());
    let link = f.store.link(work, e.key()).unwrap().unwrap();
    assert_eq!(link.remote_id, convert::to_domain_remote(RemoteId(20)));
}

/// The user unlinks "Lantern Atlas" while a pass is sending its reading:
/// the pass does not link it again, and title matching stays off for it.
#[test]
fn a_pass_in_flight_keeps_a_users_unlink() {
    let f = fixture();
    let mut e = engine(&f, true);
    e.cycle(now());
    let chapters = chapters_of(&f.store, "Lantern Atlas");
    for (at, c) in (10..).zip(chapters.iter().take(3)) {
        e.record_progress(*c, read(at)).unwrap();
    }
    let (store, key, work) = (f.store.clone(), e.key().clone(), atlas(&f));
    f.fake.before_next_update(move || {
        assert!(store.unlink_by_user(work, &key).unwrap());
    });
    e.cycle(now());
    assert_eq!(f.store.link(work, e.key()).unwrap(), None, "linked again");
    assert!(f.store.auto_link_off(e.key()).unwrap().contains(&work));
}

/// A question the pass finds for "Lantern Atlas" is not kept when the
/// user moved its link to entry 20 while the pass was sending another
/// work's reading: it was about entry 10.
#[test]
fn a_pass_in_flight_keeps_no_question_about_a_link_moved_meanwhile() {
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        30,
        "Salt Road",
        ListStatus::Current,
        1,
    ));
    let mut e = engine(&f, true);
    e.cycle(now());
    for title in ["Lantern Atlas", "Salt Road"] {
        let chapters = chapters_of(&f.store, title);
        for (at, c) in (10..).zip(chapters.iter().take(3)) {
            e.record_progress(*c, read(at)).unwrap();
        }
    }
    // Reset on the tracker: asked about, never sent.
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        10,
        "Lantern Atlas",
        ListStatus::Current,
        0,
    ));
    let (store, key, work) = (f.store.clone(), e.key().clone(), atlas(&f));
    f.fake.before_next_update(move || {
        store
            .set_link(TrackerLink {
                work,
                tracker: key,
                remote_id: convert::to_domain_remote(RemoteId(20)),
                status: None,
                score: None,
                remote_progress: None,
                synced_at: None,
            })
            .unwrap();
    });
    e.cycle(now());
    assert_eq!(counts_sent_to(&f, 30), [3], "the other work went");
    assert_eq!(f.store.sync_conflicts(e.key()).unwrap(), []);
    let link = f.store.link(work, e.key()).unwrap().unwrap();
    assert_eq!(link.remote_id, convert::to_domain_remote(RemoteId(20)));
}
