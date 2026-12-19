// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The schema, as versioned migrations.
//!
//! Never edit a migration that has been released: add a new one. The
//! version lives in SQLite's `user_version`.

use rusqlite_migration::{M, Migrations};

/// Version 1: library, progress, tracker links, outbox and title search.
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

/// Version 2: per-tracker session state that must outlive the settings
/// file. `signed_out` marks a sign-out whose token the secret store may
/// still hold, so it must not be loaded again.
const V2: &str = r"
CREATE TABLE tracker_state (
    tracker    TEXT PRIMARY KEY,
    signed_out INTEGER NOT NULL CHECK (signed_out IN (0, 1))
) STRICT;
";

/// Version 3: sync state belongs to one account (ADR 0007).
///
/// - `tracker_state.owner` is the account the links and queued changes
///   belong to; `owner_since` is when it took over from another account,
///   `NULL` for the first account on the device; `adopted_by` is that
///   first account, which reading done before any account belongs to.
/// - `tracker_state.session_open` says an account is signed in: set with
///   every claim, cleared when a session ends (a sign-out, a refused or
///   expired token). A start without it knows nobody is signed in before
///   it loads any token.
/// - `outbox.owner` is the account a change was queued for: a change is
///   only ever sent to that account. Rows from before this version have
///   no owner, and the first account to open a session adopts them, as
///   it adopts the links.
/// - `chapter_progress.completed_at` is when a chapter was last finished,
///   so an account that took over sends only what was read after it did.
///   Chapters already finished take the time of their last progress.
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

/// Version 4: changes for works known only on the tracker, such as a
/// work added to the user's lists from its page. A row names either a
/// local work (`work_id`) or a remote one (`remote_kind` and
/// `remote_id`), never both. `adds` marks a change that only creates the
/// entry: it carries the status to create it with, and is dropped
/// without a write when the tracker already has an entry. SQLite cannot
/// relax a `NOT NULL` column, so the table is rebuilt with its rows,
/// ids and queue order kept, and with its id sequence: an id is never
/// reused, even one whose row is gone.
const V4: &str = r"
CREATE TABLE outbox_v4 (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    work_id     INTEGER REFERENCES works(id) ON DELETE CASCADE,
    remote_kind TEXT CHECK (remote_kind IN ('manga', 'anime')),
    remote_id   TEXT CHECK (length(remote_id) BETWEEN 1 AND 256),
    adds        INTEGER NOT NULL DEFAULT 0 CHECK (adds IN (0, 1)),
    tracker     TEXT NOT NULL,
    chapters    INTEGER NOT NULL CHECK (chapters >= 0),
    volumes     INTEGER CHECK (volumes >= 0),
    status      TEXT CHECK (status IN
                    ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    enqueued_at INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error  TEXT,
    owner       TEXT CHECK (length(owner) BETWEEN 1 AND 128),
    CHECK ((work_id IS NULL) <> (remote_id IS NULL)),
    CHECK ((remote_kind IS NULL) = (remote_id IS NULL)),
    CHECK (adds = 0 OR (remote_id IS NOT NULL AND status IS NOT NULL AND owner IS NOT NULL))
) STRICT;
INSERT INTO outbox_v4
    (id, work_id, tracker, chapters, volumes, status, enqueued_at, attempts, last_error, owner)
    SELECT id, work_id, tracker, chapters, volumes, status, enqueued_at, attempts, last_error,
           owner
    FROM outbox;
CREATE TEMP TABLE outbox_seq AS
    SELECT coalesce((SELECT max(seq) FROM sqlite_sequence WHERE name = 'outbox'), 0) AS seq;
DROP TABLE outbox;
ALTER TABLE outbox_v4 RENAME TO outbox;
DELETE FROM sqlite_sequence WHERE name = 'outbox';
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'outbox', max((SELECT seq FROM temp.outbox_seq),
                         coalesce((SELECT max(id) FROM outbox), 0));
DROP TABLE temp.outbox_seq;
CREATE INDEX outbox_target ON outbox (tracker, work_id);
CREATE INDEX outbox_remote ON outbox (tracker, remote_kind, remote_id);
CREATE INDEX outbox_owner ON outbox (tracker, owner);
";

/// Version 5: sync conflicts and the last lists seen (ADR 0016).
///
/// - `sync_conflicts` holds the works both this device and the tracker
///   changed in ways only the user can settle: the base the last sync
///   saw, each side's values and when they changed, and which fields
///   differ. One row per work and account; another account's rows are
///   never shown or resolved.
/// - `remote_lists` is the account's lists as the last pass read them,
///   encoded by the app: shown at start before the tracker answers, and
///   the base the next pass compares with. One row per account.
/// - `tracker_links.device_progress` is this device's own progress when
///   the work last synced: the device's side of the base.
/// - `sync_conflicts.removed` marks a work the tracker no longer has
///   while this device changed it.
const V5: &str = r"
CREATE TABLE sync_conflicts (
    tracker          TEXT NOT NULL,
    owner            TEXT NOT NULL CHECK (length(owner) BETWEEN 1 AND 128),
    work_id          INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    base_progress    INTEGER NOT NULL CHECK (base_progress >= 0),
    base_status      TEXT NOT NULL CHECK (base_status IN
                         ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    base_device      INTEGER CHECK (base_device >= 0),
    local_progress   INTEGER NOT NULL CHECK (local_progress >= 0),
    local_status     TEXT NOT NULL CHECK (local_status IN
                         ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    local_at         INTEGER,
    remote_progress  INTEGER NOT NULL CHECK (remote_progress >= 0),
    remote_status    TEXT NOT NULL CHECK (remote_status IN
                         ('planning', 'current', 'completed', 'paused', 'dropped', 'repeating')),
    remote_at        INTEGER,
    progress_differs INTEGER NOT NULL CHECK (progress_differs IN (0, 1)),
    status_differs   INTEGER NOT NULL CHECK (status_differs IN (0, 1)),
    removed          INTEGER NOT NULL DEFAULT 0 CHECK (removed IN (0, 1)),
    PRIMARY KEY (tracker, owner, work_id)
) STRICT;
CREATE INDEX sync_conflicts_work ON sync_conflicts (work_id);

CREATE TABLE remote_lists (
    tracker  TEXT NOT NULL,
    owner    TEXT NOT NULL CHECK (length(owner) BETWEEN 1 AND 128),
    lists    TEXT NOT NULL,
    saved_at INTEGER NOT NULL,
    PRIMARY KEY (tracker, owner)
) STRICT;

ALTER TABLE tracker_links ADD COLUMN device_progress INTEGER CHECK (device_progress >= 0);
";

/// Version 6: a reset on the tracker the user kept (ADR 0016).
/// `tracker_links.rewatch_from` is this device's highest progress when
/// the user kept the tracker's lower value: until the tracker reaches it
/// again, reading here sends the chapter or episode just read, not that
/// old highest, and asks nothing.
const V6: &str = r"
ALTER TABLE tracker_links ADD COLUMN rewatch_from INTEGER CHECK (rewatch_from >= 0);
";

/// Version 7: reserved for editing the user's own entry
/// (`entry_edits`, `entry_conflicts`), which lands on its own branch
/// first. Empty here so that downloads keep version 8 whatever order the
/// branches merge in; the merge takes the other branch's SQL.
const V7: &str = "";

/// Version 8: torrent downloads and their files (ADR 0020).
///
/// - `downloads` has one row per info hash. `kind` says which managed
///   folder its placed paths are relative to: manga and anime each have
///   their own. `torrent` is the validated
///   metainfo (a `.torrent`, or the metadata a magnet fetched), so a
///   restart resumes without the network; `magnet` is kept when the
///   download was added by one. `feed_id` names an entry of the feeds
///   file and may outlive it. `tracker` and `remote_id` are the entry it
///   was picked for; `work_id` the local work its files went to.
/// - `downloaded` and `uploaded` are bytes over the download's whole life
///   and never go down (see download.rs).
/// - `error` is set exactly when the state is `failed`.
/// - `delete_library_copy` is the user's choice when removing: set only
///   on a removed row, which waits for the engine folder (and, if set,
///   the placed files) to be deleted before it is purged. Keeping it in
///   the row means a crash halfway through still knows what to delete.
/// - `download_files` lists the torrent's files. `rel_path` is inside the
///   engine folder, `placed_path` inside the downloads library folder;
///   volume numbers are thousandths, as `chapters.number`. A file not
///   selected is `skipped`; a placed file, and only one, has a path.
///   The folder may hold the user's own files, so a placed path is the
///   only record of what Teno put there; the store refuses two
///   downloads of the same kind recording the same one.
const V8: &str = r"
CREATE TABLE downloads (
    id                  INTEGER PRIMARY KEY,
    info_hash           BLOB NOT NULL UNIQUE CHECK (length(info_hash) IN (20, 32)),
    kind                TEXT NOT NULL CHECK (kind IN ('manga', 'anime')),
    name                TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 512),
    torrent             BLOB CHECK (length(torrent) BETWEEN 1 AND 8388608),
    magnet              TEXT CHECK (length(magnet) BETWEEN 1 AND 8192),
    feed_id             TEXT CHECK (length(feed_id) BETWEEN 1 AND 64),
    release_title       TEXT NOT NULL CHECK (length(release_title) BETWEEN 1 AND 512),
    tracker             TEXT,
    remote_id           TEXT CHECK (length(remote_id) BETWEEN 1 AND 256),
    work_id             INTEGER REFERENCES works(id) ON DELETE SET NULL,
    state               TEXT NOT NULL CHECK (state IN ('metadata', 'queued', 'downloading',
                            'paused', 'verifying', 'placing', 'seeding', 'done', 'failed',
                            'removed')),
    error               TEXT CHECK (length(error) BETWEEN 1 AND 1024),
    selected_bytes      INTEGER NOT NULL DEFAULT 0 CHECK (selected_bytes >= 0),
    downloaded          INTEGER NOT NULL DEFAULT 0 CHECK (downloaded >= 0),
    uploaded            INTEGER NOT NULL DEFAULT 0 CHECK (uploaded >= 0),
    added_at            INTEGER NOT NULL,
    completed_at        INTEGER,
    seed_until          INTEGER,
    delete_library_copy INTEGER NOT NULL DEFAULT 0 CHECK (delete_library_copy IN (0, 1)),
    CHECK (torrent IS NOT NULL OR magnet IS NOT NULL),
    CHECK ((tracker IS NULL) = (remote_id IS NULL)),
    CHECK ((error IS NOT NULL) = (state = 'failed')),
    CHECK (delete_library_copy = 0 OR state = 'removed')
) STRICT;
CREATE INDEX downloads_work ON downloads (work_id);
CREATE INDEX downloads_remote ON downloads (tracker, remote_id);

CREATE TABLE download_files (
    download_id INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
    file_index  INTEGER NOT NULL CHECK (file_index >= 0),
    rel_path    BLOB NOT NULL CHECK (length(rel_path) >= 1),
    size        INTEGER NOT NULL CHECK (size >= 0),
    selected    INTEGER NOT NULL CHECK (selected IN (0, 1)),
    volume_from INTEGER CHECK (volume_from >= 0),
    volume_to   INTEGER CHECK (volume_to >= volume_from),
    placed_path BLOB CHECK (length(placed_path) >= 1),
    status      TEXT NOT NULL CHECK (status IN ('pending', 'placed', 'unreadable', 'skipped')),
    PRIMARY KEY (download_id, file_index),
    CHECK ((volume_from IS NULL) = (volume_to IS NULL)),
    CHECK ((selected = 0) = (status = 'skipped')),
    CHECK ((placed_path IS NOT NULL) = (status = 'placed'))
) STRICT;
CREATE INDEX download_files_placed ON download_files (placed_path)
    WHERE placed_path IS NOT NULL;
";

const LIST: &[M<'static>] = &[
    M::up(V1).foreign_key_check(),
    M::up(V2),
    M::up(V3),
    M::up(V4).foreign_key_check(),
    M::up(V5),
    M::up(V6),
    M::up(V7),
    M::up(V8).foreign_key_check(),
];

/// Every migration, oldest first.
pub const MIGRATIONS: Migrations<'static> = Migrations::from_slice(LIST);

/// The schema version a fully migrated database has.
pub const LATEST: usize = LIST.len();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_valid() {
        MIGRATIONS.validate().unwrap();
    }

    #[test]
    fn a_version_1_database_gains_the_tracker_state_and_keeps_its_data() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        Migrations::from_slice(&LIST[..1])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (x'2f6c6962')", [])
            .unwrap();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usize::try_from(version).unwrap(), LATEST);
        let folders: i64 = conn
            .query_row("SELECT count(*) FROM folders", [], |r| r.get(0))
            .unwrap();
        assert_eq!(folders, 1, "the data stays");
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM tracker_state", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "no tracker is signed out to begin with");
        assert!(
            conn.execute(
                "INSERT INTO tracker_state (tracker, signed_out) VALUES ('t', 2)",
                []
            )
            .is_err(),
            "the flag is a boolean"
        );
    }

    #[test]
    fn a_version_2_database_gains_owners_and_completion_times() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        Migrations::from_slice(&LIST[..2])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO folders (id, path) VALUES (1, x'2f6c6962');
             INSERT INTO works (id, folder_id, kind, title, path)
                 VALUES (1, 1, 'manga', 'W', x'57');
             INSERT INTO chapters (id, work_id, number, path, size, modified, hash)
                 VALUES (1, 1, 1, x'31', 1, 1, zeroblob(32)),
                        (2, 1, 2, x'32', 1, 1, zeroblob(32));
             INSERT INTO chapter_progress VALUES (1, 3, 1, 40), (2, 3, 0, 50);
             INSERT INTO outbox (work_id, tracker, chapters, enqueued_at)
                 VALUES (1, 't', 1, 40);
             INSERT INTO tracker_state VALUES ('t', 0);",
        )
        .unwrap();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let done: Vec<Option<i64>> = conn
            .prepare("SELECT completed_at FROM chapter_progress ORDER BY chapter_id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(done, [Some(40), None], "a read chapter keeps its time");
        let owners: (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT (SELECT owner FROM outbox), (SELECT owner FROM tracker_state)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(owners, (None, None), "nobody owns them yet");
        assert!(
            conn.execute("UPDATE tracker_state SET owner = ''", [])
                .is_err(),
            "an owner is never empty"
        );
    }

    #[test]
    fn a_version_3_database_keeps_its_queue_and_takes_remote_works() {
        // Also: an empty queue keeps its sequence.
        let mut empty = rusqlite::Connection::open_in_memory().unwrap();
        Migrations::from_slice(&LIST[..3])
            .to_latest(&mut empty)
            .unwrap();
        empty
            .execute_batch(
                "INSERT INTO folders (id, path) VALUES (1, x'2f');
                 INSERT INTO works (id, folder_id, kind, title, path)
                     VALUES (1, 1, 'manga', 'W', x'57');
                 INSERT INTO outbox (id, work_id, tracker, chapters, enqueued_at)
                     VALUES (9, 1, 't', 1, 1);
                 DELETE FROM outbox;",
            )
            .unwrap();
        MIGRATIONS.to_latest(&mut empty).unwrap();
        let id: i64 = empty
            .query_row(
                "INSERT INTO outbox (work_id, tracker, chapters, enqueued_at)
                 VALUES (1, 't', 1, 1) RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(id, 10);

        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        Migrations::from_slice(&LIST[..3])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO folders (id, path) VALUES (1, x'2f6c6962');
             INSERT INTO works (id, folder_id, kind, title, path)
                 VALUES (1, 1, 'manga', 'W', x'57');
             INSERT INTO outbox (id, work_id, tracker, chapters, enqueued_at, attempts, owner)
                 VALUES (7, 1, 't', 3, 40, 2, 'a'),
                        (20, 1, 't', 4, 41, 0, 'a');
             DELETE FROM outbox WHERE id = 20;",
        )
        .unwrap();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let kept: (i64, i64, i64, i64, String) = conn
            .query_row(
                "SELECT id, work_id, chapters, attempts, owner FROM outbox",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(kept, (7, 1, 3, 2, "a".into()), "the row is kept as it was");
        // Ids are never reused, so the next row comes after it.
        let next: i64 = conn
            .query_row(
                "INSERT INTO outbox (remote_kind, remote_id, adds, tracker, chapters, status,
                     enqueued_at, owner)
                 VALUES ('anime', '42', 1, 't', 0, 'planning', 50, 'a') RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            next, 21,
            "the last id given out was 20, even with its row gone"
        );
        let bad = [
            // Both a local and a remote work.
            "INSERT INTO outbox (work_id, remote_kind, remote_id, tracker, chapters, enqueued_at)
                 VALUES (1, 'anime', '1', 't', 0, 1)",
            // Neither.
            "INSERT INTO outbox (tracker, chapters, enqueued_at) VALUES ('t', 0, 1)",
            // A remote id without its kind.
            "INSERT INTO outbox (remote_id, tracker, chapters, enqueued_at)
                 VALUES ('1', 't', 0, 1)",
            // An add without a status or an owner.
            "INSERT INTO outbox (remote_kind, remote_id, adds, tracker, chapters, enqueued_at,
                 owner) VALUES ('anime', '1', 1, 't', 0, 1, 'a')",
            "INSERT INTO outbox (remote_kind, remote_id, adds, tracker, chapters, status,
                 enqueued_at) VALUES ('anime', '1', 1, 't', 0, 'planning', 1)",
            // A local work that does not exist.
            "INSERT INTO outbox (work_id, tracker, chapters, enqueued_at) VALUES (9, 't', 0, 1)",
        ];
        for sql in bad {
            assert!(conn.execute(sql, []).is_err(), "refused: {sql}");
        }
        // Removing the work still removes its changes.
        conn.execute("DELETE FROM works", []).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1, "only the remote work's change is left");
    }

    /// A version 7 database with something in every table, as a device
    /// that has read, synced and met a conflict would have.
    ///
    /// Version 7 is empty on this branch (see [`V7`]). When the entry
    /// editing branch fills it, add rows to `entry_edits` and
    /// `entry_conflicts` here and both tables to [`counts`].
    fn realistic_v7() -> rusqlite::Connection {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        Migrations::from_slice(&LIST[..7])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO folders (id, path) VALUES (1, x'2f6c6962'), (2, x'2f6d616e6761');
             INSERT INTO works (id, folder_id, kind, title, path, missing_since)
                 VALUES (1, 1, 'manga', 'Example Series', x'45', NULL),
                        (2, 1, 'manga', 'Another Example', x'41', 90),
                        (3, 2, 'anime', 'Example Show', x'53', NULL);
             INSERT INTO volumes (id, work_id, number) VALUES (1, 1, 1000), (2, 1, 2000);
             INSERT INTO chapters (id, work_id, volume_id, number, path, size, modified, hash)
                 VALUES (1, 1, 1, NULL, x'7631', 10, 1, zeroblob(32)),
                        (2, 1, 2, NULL, x'7632', 20, 2, randomblob(32)),
                        (3, 2, NULL, 1500, x'6331', 30, 3, randomblob(32));
             INSERT INTO chapter_progress (chapter_id, page, completed, updated_at, completed_at)
                 VALUES (1, 40, 1, 100, 100), (2, 3, 0, 110, NULL);
             INSERT INTO tracker_state (tracker, signed_out, owner, owner_since, adopted_by,
                                        session_open)
                 VALUES ('t', 0, 'a', NULL, 'a', 1);
             INSERT INTO tracker_links (work_id, tracker, remote_id, status, score,
                                        remote_progress, synced_at, device_progress,
                                        rewatch_from)
                 VALUES (1, 't', '101', 'current', 80, 2, 120, 2, NULL),
                        (2, 't', '102', 'repeating', NULL, 0, 130, 5, 5);
             INSERT INTO outbox (work_id, tracker, chapters, enqueued_at, owner)
                 VALUES (1, 't', 3, 140, 'a');
             INSERT INTO outbox (remote_kind, remote_id, adds, tracker, chapters, status,
                                 enqueued_at, owner)
                 VALUES ('manga', '103', 1, 't', 0, 'planning', 150, 'a');
             INSERT INTO sync_conflicts VALUES
                 ('t', 'a', 1, 2, 'current', 2, 4, 'current', 160, 0, 'current', 161, 1, 0, 0);
             INSERT INTO remote_lists VALUES ('t', 'a', '[]', 170);",
        )
        .unwrap();
        conn
    }

    /// Row counts of every table that existed at version 7.
    fn counts(conn: &rusqlite::Connection) -> Vec<(&'static str, i64)> {
        [
            "folders",
            "works",
            "volumes",
            "chapters",
            "chapter_progress",
            "tracker_state",
            "tracker_links",
            "outbox",
            "sync_conflicts",
            "remote_lists",
        ]
        .into_iter()
        .map(|t| {
            let n = conn
                .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
                .unwrap();
            (t, n)
        })
        .collect()
    }

    #[test]
    fn a_version_7_database_gains_downloads_and_keeps_every_row() {
        let mut conn = realistic_v7();
        let before = counts(&conn);
        let links: Vec<(i64, Option<i64>)> = conn
            .prepare("SELECT work_id, rewatch_from FROM tracker_links ORDER BY work_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usize::try_from(version).unwrap(), LATEST);
        assert_eq!(counts(&conn), before, "every row stays");
        let after: Vec<(i64, Option<i64>)> = conn
            .prepare("SELECT work_id, rewatch_from FROM tracker_links ORDER BY work_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(after, links, "links keep their values");
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM works_fts WHERE works_fts MATCH 'example'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 3, "title search still finds the works");
        let downloads: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM downloads) + (SELECT count(*) FROM download_files)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(downloads, 0, "no download to begin with");
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
    }

    #[test]
    fn the_version_8_schema_refuses_what_a_download_cannot_be() {
        let mut conn = realistic_v7();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO downloads (id, info_hash, kind, name, magnet, release_title, work_id,
                                    state, added_at)
                 VALUES (1, zeroblob(20), 'manga', 'Example Series v01', 'magnet:?xt=urn:btih:00',
                         'Example Series v01', 1, 'queued', 200);
             INSERT INTO download_files (download_id, file_index, rel_path, size, selected,
                                         volume_from, volume_to, status)
                 VALUES (1, 0, x'61', 5, 1, 1000, 1000, 'pending'),
                        (1, 1, x'62', 5, 0, NULL, NULL, 'skipped');",
        )
        .unwrap();
        let row = |cols: &str, values: &str| {
            format!(
                "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at
                     {cols}) VALUES (randomblob(20), 'manga', 'n', 'm', 'r', 'queued', 1 {values})"
            )
        };
        let bad = [
            // An info hash of neither version.
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (zeroblob(21), 'manga', 'n', 'm', 'r', 'queued', 1)"
                .to_owned(),
            // The same torrent twice.
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (zeroblob(20), 'manga', 'n', 'm', 'r', 'queued', 1)"
                .to_owned(),
            // Neither a torrent nor a magnet.
            "INSERT INTO downloads (info_hash, kind, name, release_title, state, added_at)
                 VALUES (randomblob(20), 'manga', 'n', 'r', 'queued', 1)"
                .to_owned(),
            // A kind outside the set.
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (randomblob(20), 'book', 'n', 'm', 'r', 'queued', 1)"
                .to_owned(),
            // A state outside the set.
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (randomblob(20), 'manga', 'n', 'm', 'r', 'finished', 1)"
                .to_owned(),
            // Failed without a reason, a reason without a failure.
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (randomblob(20), 'manga', 'n', 'm', 'r', 'failed', 1)"
                .to_owned(),
            row(", error", ", 'why'"),
            // A tracker without its entry.
            row(", tracker", ", 't'"),
            // A work that does not exist.
            row(", work_id", ", 99"),
            // Negative counters.
            row(", downloaded", ", -1"),
            row(", uploaded", ", -1"),
            // Deleting the library copy of a download that is not removed.
            row(", delete_library_copy", ", 1"),
            // A torrent over 8 MiB.
            row(", torrent", ", zeroblob(8388609)"),
            // Files: a range running backwards, half a range, a selected
            // file marked skipped, a placed file without its path, a path
            // without placement, and a duplicate index.
            "INSERT INTO download_files VALUES (1, 5, x'61', 1, 1, 2000, 1000, NULL, 'pending')"
                .to_owned(),
            "INSERT INTO download_files VALUES (1, 5, x'61', 1, 1, 1000, NULL, NULL, 'pending')"
                .to_owned(),
            "INSERT INTO download_files VALUES (1, 5, x'61', 1, 1, NULL, NULL, NULL, 'skipped')"
                .to_owned(),
            "INSERT INTO download_files VALUES (1, 5, x'61', 1, 1, NULL, NULL, NULL, 'placed')"
                .to_owned(),
            "INSERT INTO download_files VALUES (1, 5, x'61', 1, 1, NULL, NULL, x'70', 'pending')"
                .to_owned(),
            "INSERT INTO download_files VALUES (1, 0, x'61', 1, 1, NULL, NULL, NULL, 'pending')"
                .to_owned(),
            "INSERT INTO download_files VALUES (9, 0, x'61', 1, 1, NULL, NULL, NULL, 'pending')"
                .to_owned(),
        ];
        for sql in &bad {
            assert!(conn.execute(sql, []).is_err(), "refused: {sql}");
        }
        // Removing the work keeps the download; removing the download
        // takes its files with it.
        conn.execute("DELETE FROM works WHERE id = 1", []).unwrap();
        let work: Option<i64> = conn
            .query_row("SELECT work_id FROM downloads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(work, None);
        conn.execute("DELETE FROM downloads", []).unwrap();
        let files: i64 = conn
            .query_row("SELECT count(*) FROM download_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 0);
    }
}
