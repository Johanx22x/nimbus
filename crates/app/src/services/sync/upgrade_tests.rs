// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A library database from an older build (schema version 3), and first
//! passes against a tracker that differs from it in every direction
//! (ADR 0016): nothing may lower or overwrite a tracker value without
//! the user's answer, each divergence is asked once, and an answer is
//! followed without asking again.

use std::{path::PathBuf, sync::Arc, time::SystemTime};

use domain::{conflict::Keep, ids::WorkId, progress::ChapterProgress, time::Timestamp};
use storage::Store;
use tracker::{
    ListStatus, MediaKind, UserId, Viewer,
    fake::{self, FakeTracker, FakeWrite},
};

use super::*;
use crate::services::session::Fixed;

const V1: &str = r"
CREATE TABLE folders (
    id   INTEGER PRIMARY KEY,
    path BLOB NOT NULL UNIQUE
) STRICT;

CREATE TABLE works (
    id            INTEGER PRIMARY KEY,
    folder_id     INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN ('manga', 'anime')),
    title         TEXT NOT NULL,
    path          BLOB NOT NULL,
    missing_since INTEGER
) STRICT;
-- Not unique: a missing work may keep a path that a present one now uses.
CREATE INDEX works_folder ON works (folder_id, path);

CREATE TABLE volumes (
    id      INTEGER PRIMARY KEY,
    work_id INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    number  INTEGER NOT NULL CHECK (number >= 0),
    UNIQUE (work_id, number)
) STRICT;

-- Paths are relative to the folder; hash is a 32-byte content digest.
CREATE TABLE chapters (
    id            INTEGER PRIMARY KEY,
    work_id       INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    volume_id     INTEGER REFERENCES volumes(id) ON DELETE SET NULL,
    number        INTEGER CHECK (number >= 0),
    title         TEXT,
    path          BLOB NOT NULL,
    size          INTEGER NOT NULL CHECK (size >= 0),
    modified      INTEGER NOT NULL,
    hash          BLOB NOT NULL CHECK (length(hash) = 32),
    missing_since INTEGER
) STRICT;
-- Not unique, for the same reason as works.
CREATE INDEX chapters_work ON chapters (work_id, path);
CREATE INDEX chapters_volume ON chapters (volume_id);

CREATE TABLE chapter_progress (
    chapter_id INTEGER PRIMARY KEY REFERENCES chapters(id) ON DELETE CASCADE,
    page       INTEGER NOT NULL CHECK (page >= 0),
    completed  INTEGER NOT NULL CHECK (completed IN (0, 1)),
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE tracker_links (
    work_id         INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    tracker         TEXT NOT NULL,
    remote_id       TEXT NOT NULL,
    status          TEXT CHECK (status IN
                        ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    score           INTEGER CHECK (score BETWEEN 0 AND 100),
    remote_progress INTEGER CHECK (remote_progress >= 0),
    synced_at       INTEGER,
    PRIMARY KEY (work_id, tracker)
) STRICT;
CREATE INDEX tracker_links_remote ON tracker_links (tracker, remote_id);

-- AUTOINCREMENT: an id is never reused, so a late ack cannot remove a
-- newer entry, and id order is queue order.
CREATE TABLE outbox (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id     INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    tracker     TEXT NOT NULL,
    chapters    INTEGER NOT NULL CHECK (chapters >= 0),
    volumes     INTEGER CHECK (volumes >= 0),
    status      TEXT CHECK (status IN
                    ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    enqueued_at INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error  TEXT
) STRICT;
CREATE INDEX outbox_target ON outbox (tracker, work_id);

-- Trigram tokens match substrings in any script, Japanese included, and
-- fold case and diacritics. Queries shorter than three characters fall
-- back to LIKE (see search.rs).
CREATE VIRTUAL TABLE works_fts USING fts5(
    title,
    content = 'works',
    content_rowid = 'id',
    tokenize = 'trigram case_sensitive 0 remove_diacritics 1'
);
CREATE TRIGGER works_fts_insert AFTER INSERT ON works BEGIN
    INSERT INTO works_fts (rowid, title) VALUES (new.id, new.title);
END;
CREATE TRIGGER works_fts_delete AFTER DELETE ON works BEGIN
    INSERT INTO works_fts (works_fts, rowid, title) VALUES ('delete', old.id, old.title);
END;
CREATE TRIGGER works_fts_update AFTER UPDATE OF title ON works BEGIN
    INSERT INTO works_fts (works_fts, rowid, title) VALUES ('delete', old.id, old.title);
    INSERT INTO works_fts (rowid, title) VALUES (new.id, new.title);
END;
";

const V2: &str = r"
CREATE TABLE tracker_state (
    tracker    TEXT PRIMARY KEY,
    signed_out INTEGER NOT NULL CHECK (signed_out IN (0, 1))
) STRICT;
";

const V3: &str = r"
ALTER TABLE tracker_state ADD COLUMN owner TEXT CHECK (length(owner) BETWEEN 1 AND 128);
ALTER TABLE tracker_state ADD COLUMN owner_since INTEGER;
ALTER TABLE tracker_state ADD COLUMN adopted_by TEXT CHECK (length(adopted_by) BETWEEN 1 AND 128);
ALTER TABLE tracker_state ADD COLUMN session_open INTEGER NOT NULL DEFAULT 0
    CHECK (session_open IN (0, 1));
ALTER TABLE outbox ADD COLUMN owner TEXT CHECK (length(owner) BETWEEN 1 AND 128);
CREATE INDEX outbox_owner ON outbox (tracker, owner);
ALTER TABLE chapter_progress ADD COLUMN completed_at INTEGER;
UPDATE chapter_progress SET completed_at = updated_at WHERE completed = 1;
";

/// A work's link in the old database.
#[derive(Clone, Copy)]
enum Link {
    /// Not linked.
    No,
    /// An old-style link that mirrors nothing.
    Bare,
    /// A link mirroring this status and progress.
    At(&'static str, u32),
}

struct W {
    title: &'static str,
    read: u32,
    link: Link,
    outbox: Option<(u32, Option<&'static str>)>,
    tracker: Option<(ListStatus, u32)>,
}

const LONG_AGO: i64 = 1_600_000_000_000;
const SYNCED: i64 = 1_750_000_000_000;

fn works() -> Vec<W> {
    use ListStatus::*;
    let w = |title, read, link, outbox, tracker| W {
        title,
        read,
        link,
        outbox,
        tracker,
    };
    vec![
        w("Alpha", 5, Link::At("current", 5), None, Some((Current, 5))),
        w("Bravo", 9, Link::At("current", 5), None, Some((Current, 5))),
        w(
            "Charlie",
            5,
            Link::At("current", 5),
            None,
            Some((Current, 8)),
        ),
        w(
            "Delta",
            10,
            Link::At("current", 10),
            None,
            Some((Current, 2)),
        ),
        w("Echo", 1, Link::At("current", 10), None, Some((Current, 2))),
        w(
            "Foxtrot",
            9,
            Link::At("current", 5),
            Some((9, None)),
            Some((Current, 5)),
        ),
        w(
            "Golf",
            9,
            Link::At("current", 5),
            Some((9, None)),
            Some((Current, 7)),
        ),
        w(
            "Hotel",
            9,
            Link::At("current", 5),
            Some((9, None)),
            Some((Current, 2)),
        ),
        w(
            "India",
            9,
            Link::At("current", 5),
            Some((9, None)),
            Some((Current, 12)),
        ),
        w(
            "Juliet",
            5,
            Link::At("current", 5),
            Some((5, Some("completed"))),
            Some((Paused, 5)),
        ),
        w("Kilo", 9, Link::At("current", 5), Some((9, None)), None),
        w("Lima", 5, Link::At("current", 5), None, None),
        w("Mike", 9, Link::Bare, Some((9, None)), Some((Current, 2))),
        w("November", 30, Link::No, None, Some((Current, 3))),
        w("Oscar", 2, Link::No, None, Some((Current, 6))),
        w(
            "Quebec",
            7,
            Link::At("current", 3),
            None,
            Some((Dropped, 3)),
        ),
        w("Romeo", 4, Link::At("current", 5), None, Some((Current, 5))),
    ]
}

fn v3_db(path: &std::path::Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(V1).unwrap();
    conn.execute_batch(V2).unwrap();
    conn.execute_batch(V3).unwrap();
    conn.execute_batch("PRAGMA user_version = 3; BEGIN;")
        .unwrap();
    conn.execute(
        "INSERT INTO folders (id, path) VALUES (1, ?1)",
        [b"/lib".to_vec()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tracker_state (tracker, signed_out, owner, owner_since, adopted_by, session_open)
         VALUES ('fake', 0, '7', NULL, '7', 1)",
        [],
    )
    .unwrap();
    let mut ch = 1i64;
    for (i, w) in works().iter().enumerate() {
        let id = i64::try_from(i).unwrap() + 1;
        conn.execute(
            "INSERT INTO works (id, folder_id, kind, title, path) VALUES (?1, 1, 'manga', ?2, ?3)",
            rusqlite::params![id, w.title, w.title.as_bytes().to_vec()],
        )
        .unwrap();
        for n in 1..=40i64 {
            let mut hash = vec![0u8; 32];
            hash[0] = u8::try_from(id).unwrap();
            hash[1] = u8::try_from(n).unwrap();
            conn.execute(
                "INSERT INTO chapters (id, work_id, number, path, size, modified, hash)
                 VALUES (?1, ?2, ?3, ?4, 10, 1, ?5)",
                rusqlite::params![
                    ch,
                    id,
                    n * 1000,
                    format!("{}/{n}.cbz", w.title).into_bytes(),
                    hash
                ],
            )
            .unwrap();
            if n <= i64::from(w.read) {
                conn.execute(
                    "INSERT INTO chapter_progress (chapter_id, page, completed, updated_at, completed_at)
                     VALUES (?1, 20, 1, ?2, ?2)",
                    rusqlite::params![ch, LONG_AGO + n],
                )
                .unwrap();
            }
            ch += 1;
        }
        match w.link {
            Link::At(status, count) => {
                conn.execute(
                    "INSERT INTO tracker_links (work_id, tracker, remote_id, status, score, remote_progress, synced_at)
                     VALUES (?1, 'fake', ?2, ?3, NULL, ?4, ?5)",
                    rusqlite::params![id, (100 + id).to_string(), status, count, SYNCED],
                )
                .unwrap();
            }
            Link::Bare => {
                conn.execute(
                    "INSERT INTO tracker_links (work_id, tracker, remote_id) VALUES (?1, 'fake', ?2)",
                    rusqlite::params![id, (100 + id).to_string()],
                )
                .unwrap();
            }
            Link::No => {}
        }
        if let Some((chapters, status)) = w.outbox {
            conn.execute(
                "INSERT INTO outbox (work_id, tracker, chapters, status, enqueued_at, owner)
                 VALUES (?1, 'fake', ?2, ?3, ?4, '7')",
                rusqlite::params![id, chapters, status, SYNCED + 1000],
            )
            .unwrap();
        }
    }
    // Another account's queued change for Alpha: never sent.
    conn.execute(
        "INSERT INTO outbox (work_id, tracker, chapters, enqueued_at, owner)
         VALUES (1, 'fake', 33, ?1, '8')",
        [SYNCED],
    )
    .unwrap();
    conn.execute_batch("COMMIT;").unwrap();
}

struct F {
    _dir: tempfile::TempDir,
    store: Store,
    fake: Arc<FakeTracker>,
    backups: PathBuf,
}

fn setup() -> F {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite3");
    v3_db(&path);
    let store = Store::open(&path).unwrap();
    let fake = Arc::new(FakeTracker::new(Viewer {
        id: UserId(7),
        name: "example-reader".into(),
        display_adult: None,
        title_language: None,
        avatar: None,
    }));
    for (i, w) in works().iter().enumerate() {
        if let Some((status, count)) = w.tracker {
            fake.put_entry(fake::entry(
                MediaKind::Manga,
                101 + u64::try_from(i).unwrap(),
                w.title,
                status,
                count,
            ));
        }
    }
    F {
        backups: dir.path().join("b"),
        _dir: dir,
        store,
        fake,
    }
}

fn engine(f: &F) -> Engine {
    Engine::new(
        f.store.clone(),
        f.fake.clone(),
        Box::new(Fixed(Some(super::tests::token()))),
        f.backups.clone(),
    )
}

fn title_of(id: u64) -> &'static str {
    works()[usize::try_from(id - 101).unwrap()].title
}

fn describe(writes: &[FakeWrite]) -> Vec<String> {
    writes
        .iter()
        .map(|w| match w {
            FakeWrite::UpdateEntry(u) => format!(
                "{}: create={} status={:?} progress={:?}",
                title_of(u.media.0),
                u.entry.is_none(),
                u.status,
                u.progress.map(|p| p.count)
            ),
            other => format!("{other:?}"),
        })
        .collect()
}

fn work(store: &Store, title: &str) -> WorkId {
    store
        .works(None)
        .unwrap()
        .into_iter()
        .find(|w| w.title == title)
        .unwrap()
        .id
}

/// The titles of the works waiting for the user.
fn asked(f: &F) -> Vec<String> {
    let names: std::collections::BTreeMap<WorkId, String> = f
        .store
        .works(None)
        .unwrap()
        .into_iter()
        .map(|w| (w.id, w.title))
        .collect();
    f.store
        .sync_conflicts(&key())
        .unwrap()
        .into_iter()
        .map(|c| names[&c.work].clone())
        .collect()
}

fn key() -> domain::tracker::TrackerKey {
    domain::tracker::TrackerKey::new("fake").unwrap()
}

/// The writes since `from`, described.
fn writes_since(f: &F, from: usize) -> Vec<String> {
    describe(&f.fake.writes()[from..])
}

fn asked_of<'a>(f: &F, title: &str, all: &'a [SyncConflict]) -> &'a SyncConflict {
    let w = work(&f.store, title);
    all.iter().find(|c| c.work == w).unwrap()
}

fn complete(e: &Engine, store: &Store, title: &str, n: usize) {
    let w = work(store, title);
    let ch = store.chapters(w).unwrap()[n - 1].id;
    e.record_progress(
        ch,
        ChapterProgress {
            page: 20,
            completed: true,
            updated_at: Timestamp::from_millis(SYNCED + 50_000),
        },
    )
    .unwrap();
}

/// The questions of the first pass, in work order.
const ASKED: [&str; 8] = [
    "Bravo", "Delta", "Hotel", "Juliet", "Kilo", "Mike", "November", "Quebec",
];

#[test]
fn an_upgraded_database_writes_only_what_is_clearly_right() {
    let f = setup();
    let mut e = engine(&f);
    e.cycle(SystemTime::now());
    // Only this device's reading over an unchanged or lower-but-rising
    // tracker goes. Never Mike's 9 over 2 without a base, nor November's
    // 30 over 3 as it is linked, nor another account's row.
    assert_eq!(
        writes_since(&f, 0),
        [
            "Foxtrot: create=false status=None progress=Some(9)",
            "Golf: create=false status=None progress=Some(9)",
        ]
    );
    assert_eq!(asked(&f), ASKED);
    // Nothing more, and no question twice.
    e.cycle(SystemTime::now());
    assert_eq!(writes_since(&f, 2), Vec::<String>::new());
    assert_eq!(asked(&f), ASKED);
}

#[test]
fn a_held_question_is_not_settled_when_the_tracker_climbs_back() {
    let f = setup();
    let mut e = engine(&f);
    e.cycle(SystemTime::now());
    let n = f.fake.writes().len();
    // Reset to 2, rewatched to 7, still below this device's 9.
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        108,
        "Hotel",
        ListStatus::Current,
        7,
    ));
    // Above this device's 10.
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        104,
        "Delta",
        ListStatus::Current,
        11,
    ));
    e.cycle(SystemTime::now());
    assert_eq!(writes_since(&f, n), Vec::<String>::new());
    assert_eq!(asked(&f), ASKED);
    let all = f.store.sync_conflicts(&key()).unwrap();
    assert_eq!(
        asked_of(&f, "Hotel", &all).tracker.progress,
        7,
        "asked as it is now"
    );
    assert_eq!(asked_of(&f, "Delta", &all).tracker.progress, 11);
}

#[test]
fn a_held_question_goes_once_both_sides_agree() {
    let f = setup();
    let mut e = engine(&f);
    e.cycle(SystemTime::now());
    let n = f.fake.writes().len();
    f.fake.put_entry(fake::entry(
        MediaKind::Manga,
        108,
        "Hotel",
        ListStatus::Current,
        9,
    ));
    e.cycle(SystemTime::now());
    assert_eq!(writes_since(&f, n), Vec::<String>::new());
    assert!(!asked(&f).contains(&"Hotel".to_owned()));
    let hotel = work(&f.store, "Hotel");
    assert!(
        f.store
            .outbox_dequeue(&key(), 100)
            .unwrap()
            .iter()
            .all(|o| o.target != domain::outbox::OutboxTarget::Work(hotel)),
        "its held row went without a write"
    );
}

#[test]
fn reading_done_signed_out_is_asked_once_then_followed() {
    let f = setup();
    let mut e = engine(&f);
    e.cycle(SystemTime::now());
    // Bravo: read to 9 while signed out, 5 on the tracker.
    let bravo = work(&f.store, "Bravo");
    assert!(
        e.resolve_conflict(bravo, Keep::Device, SystemTime::now())
            .unwrap()
    );
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    assert_eq!(
        writes_since(&f, n),
        ["Bravo: create=false status=None progress=Some(9)"]
    );
    // Reading on goes as usual, without a question.
    complete(&e, &f.store, "Bravo", 10);
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    assert_eq!(
        writes_since(&f, n),
        ["Bravo: create=false status=None progress=Some(10)"]
    );
    assert!(!asked(&f).contains(&"Bravo".to_owned()));
}

#[test]
fn answers_are_followed_without_asking_again() {
    let f = setup();
    let mut e = engine(&f);
    e.cycle(SystemTime::now());
    let now = SystemTime::now();
    let keep = |title, k| assert!(e.resolve_conflict(work(&f.store, title), k, now).unwrap());
    keep("Juliet", Keep::Device);
    keep("Hotel", Keep::Tracker);
    keep("Kilo", Keep::Device);
    keep("Delta", Keep::Tracker);
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    assert_eq!(
        writes_since(&f, n),
        [
            "Juliet: create=false status=Some(Completed) progress=None",
            "Kilo: create=true status=Some(Current) progress=Some(9)",
        ]
    );
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    assert_eq!(writes_since(&f, n), Vec::<String>::new());
    // The kept resets are rewatches: the chapter just read goes, past
    // the tracker, and nothing asks.
    complete(&e, &f.store, "Delta", 11);
    complete(&e, &f.store, "Hotel", 3);
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    assert_eq!(
        writes_since(&f, n),
        [
            "Delta: create=false status=None progress=Some(11)",
            "Hotel: create=false status=None progress=Some(3)",
        ]
    );
    for title in ["Juliet", "Hotel", "Kilo", "Delta"] {
        assert!(!asked(&f).contains(&title.to_owned()), "{title}");
    }
    // The rest kept as the tracker has them: nothing is written, and
    // nothing is asked again.
    for c in f.store.sync_conflicts(&key()).unwrap() {
        e.resolve_conflict(c.work, Keep::Tracker, now).unwrap();
    }
    let n = f.fake.writes().len();
    e.cycle(SystemTime::now());
    e.cycle(SystemTime::now());
    assert_eq!(writes_since(&f, n), Vec::<String>::new());
    assert_eq!(asked(&f), Vec::<String>::new());
}
