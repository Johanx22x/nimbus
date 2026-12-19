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

/// Version 7 is the M2 downloads migration, on its own branch. Until it
/// merges this placeholder holds its number. It changes nothing. Version 8
/// below must stay 8, so the merge replaces this line with the real
/// migration, and no database migrated on this branch alone is ever
/// released.
const V7: &str = "";

/// Version 8: editing the user's own entry (ADR 0016, entry fields).
///
/// - `entry_edits` is the entry outbox: one row per work, account and
///   field, with the value to set, the tracker's value when the user
///   first changed it (`base`) and, for a removal, the end of its undo
///   window (`not_before`). Values are encoded by `storage::entry`.
///   A newer edit of the same field replaces the row with a new id at the
///   back of the queue, keeping the base. An edit back to the base
///   deletes the row. A removal (`field = 'delete'`) and a favourite
///   (`'favourite'`) are rows of their own. Rows are kept, like the
///   outbox's, until their account has them: another account's are held.
/// - `entry_conflicts` holds the fields both sides changed to different
///   values: one row per work, account and field, with the base, both
///   values and when each changed. A removal's question also keeps the
///   tracker's entry as it is now (`remote_entry`).
const V8: &str = r"
CREATE TABLE entry_edits (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    tracker     TEXT NOT NULL,
    owner       TEXT NOT NULL CHECK (length(owner) BETWEEN 1 AND 128),
    remote_kind TEXT NOT NULL CHECK (remote_kind IN ('manga', 'anime')),
    remote_id   TEXT NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 256),
    field       TEXT NOT NULL CHECK (length(field) BETWEEN 1 AND 1024),
    value       TEXT NOT NULL,
    base        TEXT NOT NULL,
    not_before  INTEGER,
    enqueued_at INTEGER NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error  TEXT,
    UNIQUE (tracker, owner, remote_kind, remote_id, field)
) STRICT;
CREATE INDEX entry_edits_owner ON entry_edits (tracker, owner);

CREATE TABLE entry_conflicts (
    tracker      TEXT NOT NULL,
    owner        TEXT NOT NULL CHECK (length(owner) BETWEEN 1 AND 128),
    remote_kind  TEXT NOT NULL CHECK (remote_kind IN ('manga', 'anime')),
    remote_id    TEXT NOT NULL CHECK (length(remote_id) BETWEEN 1 AND 256),
    field        TEXT NOT NULL CHECK (length(field) BETWEEN 1 AND 1024),
    base         TEXT NOT NULL,
    local        TEXT NOT NULL,
    local_at     INTEGER NOT NULL,
    remote       TEXT NOT NULL,
    remote_entry TEXT,
    remote_at    INTEGER,
    PRIMARY KEY (tracker, owner, remote_kind, remote_id, field)
) STRICT;
";

const LIST: &[M<'static>] = &[
    M::up(V1).foreign_key_check(),
    M::up(V2),
    M::up(V3),
    M::up(V4).foreign_key_check(),
    M::up(V5),
    M::up(V6),
    M::up(V7),
    M::up(V8),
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
}
