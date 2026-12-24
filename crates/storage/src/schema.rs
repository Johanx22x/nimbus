// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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

/// Version 7: editing the user's own entry (ADR 0016, entry fields).
///
/// - `entry_edits` is the entry outbox: one row per work, account and
///   field, with the value to set, the tracker's value when the user
///   first changed it (`base`) and, for a removal, the end of its undo
///   window (`not_before`, cleared once the window ran out while the app
///   was open). A side effect names the field that caused it (`cause`).
///   Values are encoded by `storage::entry`.
///   A newer edit of the same field replaces the row with a new id at the
///   back of the queue, keeping the base. An edit back to the base
///   deletes the row. A removal (`field = 'delete'`) and a favourite
///   (`'favourite'`) are rows of their own. Rows are kept, like the
///   outbox's, until their account has them: another account's are held.
/// - `entry_conflicts` holds the fields both sides changed to different
///   values: one row per work, account and field, with the base, both
///   values and when each changed. A removal's question also keeps the
///   tracker's entry as it is now (`remote_entry`).
const V7: &str = r"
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
    cause       TEXT CHECK (cause IS NULL OR length(cause) BETWEEN 1 AND 1024),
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

/// Version 8: torrent downloads and their files (ADR 0020).
///
/// - `downloads` has one live row per info hash: a removed row keeps
///   its records until its cleanup is done and it is purged, and the same
///   torrent may meanwhile be added again as a new row. `kind` says which
///   managed folder its placed paths are relative to: manga and anime each
///   have their own. `torrent` is the validated
///   metainfo (a `.torrent`, or the metadata a magnet fetched), so a
///   restart resumes without the network; `magnet` is kept when the
///   download was added by one. `feed_id` names an entry of the feeds
///   file and may outlive it. `tracker` and `remote_id` are the entry it
///   was picked for; `work_id` the local work its files went to.
///   `work_title` is that work's title in the user's title language when
///   the download was started, which names its work folder on any later
///   start. `library_root` is the managed folder its files were first
///   placed into, absolute, set once before the first file and never
///   changed: the setting may move later (only with every download
///   done), and a placed path is always read against this root.
/// - `downloaded` and `uploaded` are bytes over the download's whole life
///   and never go down (see download.rs).
/// - `error` is set exactly when the state is `failed`.
/// - `delete_library_copy` is the user's choice when removing: set only
///   on a removed row, which waits for the engine folder (and, if set,
///   the placed files) to be deleted before it is purged. Keeping it in
///   the row means a crash halfway through still knows what to delete.
///   Only a removed row may be deleted.
/// - `download_files` lists the torrent's files, each `rel_path` once.
///   `rel_path` is inside the engine folder; `intent_path` and
///   `placed_path` inside the managed folder of the download's `kind`,
///   copied from the download (and held to it by the foreign key) so the
///   database itself keeps paths unique per kind. Volume numbers are
///   thousandths, as `chapters.number`. A file not selected is `skipped`.
///   A pending file may hold the path placement is about to create
///   (`intent_path`); a placed file, and only one, has its path, its
///   modification time and its content hash, which removal compares
///   before it deletes anything. Once placed, a file's record no longer
///   changes and stays until its download is removed.
/// - The folder may hold the user's own files, so a placed path is the
///   only record of what Nimbus put there: no two files of the same kind,
///   of any download, removed ones included, hold the same intended or
///   placed path. Paths are compared as exact bytes: Linux file names are
///   case-sensitive. On a case-insensitive file system two records could
///   name one file; the size, time and hash check before deleting is
///   then what keeps the other file.
/// - `link_conflict` is set when placement found the download's work
///   linked to another entry of the tracker it was picked for and left
///   the link as it was, and cleared once the user keeps the link: the
///   Downloads screen shows it across restarts, since placement does not
///   run again for a placed download.
/// - `tracker_links.cover_url` is the cover image address the tracker
///   last gave for the linked entry, as sync read it from the lists or a
///   page showed it, so a linked work keeps the tracker's cover once its
///   entry leaves the lists. It is checked again when read, cleared when
///   the link moves to another entry, and `NULL` for links from before.
/// - `auto_link_off` lists the works the user unlinked from a tracker, so
///   sync's title matching does not link them to that tracker again. Any
///   new link of the work to that tracker clears it.
/// - `download_folders` lists the work folders Nimbus created itself in a
///   managed folder (`root`, absolute; recorded right after creating one,
///   never for one that was already there), so removal may delete a work
///   folder only if it is listed and empty. Paths are unique per kind
///   across roots in `download_files`, which at worst gives a file in a
///   new root a ` (2)` it did not need.
const V8: &str = r"
ALTER TABLE tracker_links ADD COLUMN cover_url TEXT DEFAULT NULL
    CHECK (cover_url IS NULL OR length(cover_url) BETWEEN 1 AND 2048);

CREATE TABLE downloads (
    id                  INTEGER PRIMARY KEY,
    info_hash           BLOB NOT NULL CHECK (length(info_hash) IN (20, 32)),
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
    work_title          TEXT CHECK (length(work_title) BETWEEN 1 AND 512),
    library_root        BLOB CHECK (length(library_root) >= 1),
    link_conflict       INTEGER NOT NULL DEFAULT 0 CHECK (link_conflict IN (0, 1)),
    UNIQUE (id, kind),
    CHECK (torrent IS NOT NULL OR magnet IS NOT NULL),
    CHECK ((tracker IS NULL) = (remote_id IS NULL)),
    CHECK ((error IS NOT NULL) = (state = 'failed')),
    CHECK (delete_library_copy = 0 OR state = 'removed')
) STRICT;
CREATE UNIQUE INDEX downloads_live_hash ON downloads (info_hash) WHERE state != 'removed';
CREATE INDEX downloads_work ON downloads (work_id);
CREATE INDEX downloads_remote ON downloads (tracker, remote_id);
CREATE TRIGGER downloads_purge_only_removed BEFORE DELETE ON downloads
    WHEN OLD.state != 'removed'
BEGIN
    SELECT RAISE(ABORT, 'a download is removed before it is purged');
END;
CREATE TRIGGER downloads_removed_is_final BEFORE UPDATE OF state ON downloads
    WHEN OLD.state = 'removed' AND NEW.state != 'removed'
BEGIN
    SELECT RAISE(ABORT, 'a removed download stays removed');
END;

CREATE TABLE download_files (
    download_id     INTEGER NOT NULL,
    kind            TEXT NOT NULL,
    file_index      INTEGER NOT NULL CHECK (file_index >= 0),
    rel_path        BLOB NOT NULL CHECK (length(rel_path) >= 1),
    size            INTEGER NOT NULL CHECK (size >= 0),
    selected        INTEGER NOT NULL CHECK (selected IN (0, 1)),
    volume_from     INTEGER CHECK (volume_from >= 0),
    volume_to       INTEGER CHECK (volume_to >= volume_from),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'placed', 'unreadable',
                        'skipped')),
    intent_path     BLOB CHECK (length(intent_path) >= 1),
    placed_path     BLOB CHECK (length(placed_path) >= 1),
    placed_modified INTEGER,
    placed_hash     BLOB CHECK (length(placed_hash) = 32),
    PRIMARY KEY (download_id, file_index),
    UNIQUE (download_id, rel_path),
    FOREIGN KEY (download_id, kind) REFERENCES downloads (id, kind) ON DELETE CASCADE,
    CHECK ((volume_from IS NULL) = (volume_to IS NULL)),
    CHECK ((selected = 0) = (status = 'skipped')),
    CHECK ((placed_path IS NOT NULL) = (status = 'placed')),
    CHECK ((placed_modified IS NOT NULL) = (status = 'placed')),
    CHECK ((placed_hash IS NOT NULL) = (status = 'placed')),
    CHECK (intent_path IS NULL OR status = 'pending')
) STRICT;
CREATE UNIQUE INDEX download_files_paths
    ON download_files (kind, coalesce(placed_path, intent_path))
    WHERE placed_path IS NOT NULL OR intent_path IS NOT NULL;
CREATE TRIGGER download_files_placed_stay BEFORE UPDATE ON download_files
    WHEN OLD.status = 'placed'
     AND (NEW.status IS NOT 'placed'
          OR NEW.placed_path IS NOT OLD.placed_path
          OR NEW.placed_modified IS NOT OLD.placed_modified
          OR NEW.placed_hash IS NOT OLD.placed_hash
          OR NEW.download_id IS NOT OLD.download_id
          OR NEW.file_index IS NOT OLD.file_index
          OR NEW.rel_path IS NOT OLD.rel_path
          OR NEW.kind IS NOT OLD.kind)
BEGIN
    SELECT RAISE(ABORT, 'a placed file keeps its record');
END;
CREATE TRIGGER download_files_placed_kept BEFORE DELETE ON download_files
    WHEN OLD.status = 'placed'
     AND EXISTS (SELECT 1 FROM downloads WHERE id = OLD.download_id AND state != 'removed')
BEGIN
    SELECT RAISE(ABORT, 'a placed file keeps its record until its download is removed');
END;

CREATE TABLE download_folders (
    kind       TEXT NOT NULL CHECK (kind IN ('manga', 'anime')),
    root       BLOB NOT NULL CHECK (length(root) >= 1),
    path       BLOB NOT NULL CHECK (length(path) >= 1),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (kind, root, path)
) STRICT, WITHOUT ROWID;

CREATE TABLE auto_link_off (
    work_id INTEGER NOT NULL REFERENCES works(id) ON DELETE CASCADE,
    tracker TEXT NOT NULL,
    PRIMARY KEY (work_id, tracker)
) STRICT, WITHOUT ROWID;
";

/// Version 9: anime episodes, playback and the stream cache (ADRs 0024,
/// 0025, 0026).
///
/// - An episode file is a `chapters` row of an anime work, its number
///   the episode in thousandths, so work progress and sync count episodes
///   as they count chapters. `chapters.hash_scheme` says how its `hash`
///   was taken: 1 the whole file (every chapter before this version), 2
///   the size and the first and last 16 MiB (video files the scanner
///   finds). `chapters.season` is the season its name gives.
/// - `chapter_progress.position_ms` and `duration_ms` are where playback
///   of an episode stopped and the duration mpv reported, both or
///   neither, the position never past the duration, which is at most
///   48 h (what the player accepts, ADR 0024). `played_ms` is the real
///   played time the player's watch clock counted, the credit a later
///   session starts from: never past the duration, and only with one. A
///   saved position is never credit. `completed` is "watched" for an
///   episode, `completed_at` when.
/// - `chapter_companions` lists the external subtitle and audio files
///   beside an episode, by path relative to the library folder. They go
///   with their chapter.
/// - `downloads.purpose` is why a download exists: `download` (placed in
///   the managed folder, as before) or `cache` (an episode the user
///   played, kept in the engine's stream cache and never placed). Only
///   anime is cached. A cached download may be promoted to a download,
///   never the other way.
/// - `download_files` gains what the anime parser read of each file:
///   `role`, the video a companion goes with (`companion_of`, a `video`
///   row of the same download), `season` and `episode_from`/`episode_to`
///   (both or neither, in thousandths); and, for a video still in the
///   engine, where playback got to (`position_ms`, `duration_ms` and
///   `played_ms`, as on `chapter_progress`), when it was watched (`watched_at`) and when it
///   was last played (`last_played_at`, the cache's eviction order).
///   These are anime-only, and `volume_from`/`volume_to` manga-only: a
///   volume an anime row had before this version is dropped, since it
///   was only a manga reading of an episode's name.
/// - A file of a cached download is never placed, nor about to be.
/// - `track_prefs` keeps the audio and subtitle tracks chosen for a work,
///   or for a tracker entry with no local work yet: one row per owner.
const V9: &str = r"
ALTER TABLE chapters ADD COLUMN hash_scheme INTEGER NOT NULL DEFAULT 1
    CHECK (hash_scheme IN (1, 2));
ALTER TABLE chapters ADD COLUMN season INTEGER CHECK (season >= 0);

ALTER TABLE chapter_progress ADD COLUMN position_ms INTEGER CHECK (position_ms >= 0);
ALTER TABLE chapter_progress ADD COLUMN duration_ms INTEGER
    CHECK ((duration_ms IS NULL) = (position_ms IS NULL)
           AND (duration_ms IS NULL
                OR (duration_ms BETWEEN 1 AND 172800000 AND position_ms <= duration_ms)));
ALTER TABLE chapter_progress ADD COLUMN played_ms INTEGER
    CHECK (played_ms IS NULL
           OR (played_ms >= 0 AND duration_ms IS NOT NULL AND played_ms <= duration_ms));

CREATE TABLE chapter_companions (
    chapter_id INTEGER NOT NULL REFERENCES chapters(id) ON DELETE CASCADE,
    path       BLOB NOT NULL CHECK (length(path) >= 1),
    role       TEXT NOT NULL CHECK (role IN ('subtitle', 'audio')),
    language   TEXT CHECK (length(language) BETWEEN 1 AND 16),
    label      TEXT CHECK (length(label) BETWEEN 1 AND 128),
    PRIMARY KEY (chapter_id, path)
) STRICT, WITHOUT ROWID;

ALTER TABLE downloads ADD COLUMN purpose TEXT NOT NULL DEFAULT 'download'
    CHECK (purpose IN ('download', 'cache') AND (purpose = 'download' OR kind = 'anime'));
CREATE INDEX downloads_purpose ON downloads (purpose) WHERE purpose != 'download';
CREATE TRIGGER downloads_cache_promotes_only BEFORE UPDATE OF purpose ON downloads
    WHEN OLD.purpose = 'download' AND NEW.purpose != 'download'
BEGIN
    SELECT RAISE(ABORT, 'a download never becomes a cached stream');
END;

UPDATE download_files SET volume_from = NULL, volume_to = NULL WHERE kind != 'manga';
ALTER TABLE download_files ADD COLUMN role TEXT
    CHECK (role IS NULL
           OR (role IN ('video', 'subtitle', 'audio', 'font', 'other') AND kind = 'anime'));
ALTER TABLE download_files ADD COLUMN companion_of INTEGER
    CHECK (companion_of IS NULL OR role IN ('subtitle', 'audio', 'font'));
ALTER TABLE download_files ADD COLUMN season INTEGER
    CHECK (season IS NULL OR (season >= 0 AND kind = 'anime'));
ALTER TABLE download_files ADD COLUMN episode_from INTEGER
    CHECK (episode_from IS NULL OR (episode_from >= 0 AND kind = 'anime'));
ALTER TABLE download_files ADD COLUMN episode_to INTEGER
    CHECK ((episode_to IS NULL) = (episode_from IS NULL)
           AND (episode_to IS NULL OR episode_to >= episode_from));
ALTER TABLE download_files ADD COLUMN position_ms INTEGER
    CHECK (position_ms IS NULL OR (position_ms >= 0 AND role = 'video'));
ALTER TABLE download_files ADD COLUMN duration_ms INTEGER
    CHECK ((duration_ms IS NULL) = (position_ms IS NULL)
           AND (duration_ms IS NULL
                OR (duration_ms BETWEEN 1 AND 172800000 AND position_ms <= duration_ms)));
ALTER TABLE download_files ADD COLUMN played_ms INTEGER
    CHECK (played_ms IS NULL
           OR (played_ms >= 0 AND duration_ms IS NOT NULL AND played_ms <= duration_ms));
ALTER TABLE download_files ADD COLUMN watched_at INTEGER
    CHECK (watched_at IS NULL OR role = 'video');
ALTER TABLE download_files ADD COLUMN last_played_at INTEGER
    CHECK ((last_played_at IS NULL OR role = 'video')
           AND (last_played_at IS NOT NULL OR (position_ms IS NULL AND watched_at IS NULL)));

CREATE TRIGGER download_files_volumes_insert BEFORE INSERT ON download_files
    WHEN NEW.kind != 'manga' AND (NEW.volume_from IS NOT NULL OR NEW.volume_to IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'only a manga file has volumes');
END;
CREATE TRIGGER download_files_volumes_update
    BEFORE UPDATE OF kind, volume_from, volume_to ON download_files
    WHEN NEW.kind != 'manga' AND (NEW.volume_from IS NOT NULL OR NEW.volume_to IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'only a manga file has volumes');
END;
CREATE TRIGGER download_files_companion_insert BEFORE INSERT ON download_files
    WHEN NEW.companion_of IS NOT NULL
     AND NOT EXISTS (SELECT 1 FROM download_files
                     WHERE download_id = NEW.download_id AND file_index = NEW.companion_of
                       AND role = 'video')
BEGIN
    SELECT RAISE(ABORT, 'a companion goes with a video of the same download');
END;
CREATE TRIGGER download_files_companion_update
    BEFORE UPDATE OF download_id, companion_of ON download_files
    WHEN NEW.companion_of IS NOT NULL
     AND NOT EXISTS (SELECT 1 FROM download_files
                     WHERE download_id = NEW.download_id AND file_index = NEW.companion_of
                       AND role = 'video')
BEGIN
    SELECT RAISE(ABORT, 'a companion goes with a video of the same download');
END;
CREATE TRIGGER download_files_video_keeps_companions
    BEFORE UPDATE OF download_id, file_index, role ON download_files
    WHEN OLD.role = 'video'
     AND (NEW.role IS NOT 'video' OR NEW.file_index != OLD.file_index
          OR NEW.download_id != OLD.download_id)
     AND EXISTS (SELECT 1 FROM download_files
                 WHERE download_id = OLD.download_id AND companion_of = OLD.file_index)
BEGIN
    SELECT RAISE(ABORT, 'a video with companions stays a video');
END;
CREATE TRIGGER download_files_cache_insert BEFORE INSERT ON download_files
    WHEN (NEW.status = 'placed' OR NEW.intent_path IS NOT NULL)
     AND (SELECT purpose FROM downloads WHERE id = NEW.download_id) = 'cache'
BEGIN
    SELECT RAISE(ABORT, 'a cached file is never placed');
END;
CREATE TRIGGER download_files_cache_update
    BEFORE UPDATE OF download_id, status, intent_path ON download_files
    WHEN (NEW.status = 'placed' OR NEW.intent_path IS NOT NULL)
     AND (SELECT purpose FROM downloads WHERE id = NEW.download_id) = 'cache'
BEGIN
    SELECT RAISE(ABORT, 'a cached file is never placed');
END;

CREATE TABLE track_prefs (
    work_id    INTEGER REFERENCES works(id) ON DELETE CASCADE,
    tracker    TEXT CHECK (length(tracker) BETWEEN 1 AND 64),
    remote_id  TEXT CHECK (length(remote_id) BETWEEN 1 AND 256),
    audio_lang TEXT CHECK (length(audio_lang) BETWEEN 1 AND 16),
    audio_name TEXT CHECK (length(audio_name) BETWEEN 1 AND 128),
    sub_lang   TEXT CHECK (length(sub_lang) BETWEEN 1 AND 16),
    sub_name   TEXT CHECK (length(sub_name) BETWEEN 1 AND 128),
    subs_on    INTEGER NOT NULL CHECK (subs_on IN (0, 1)),
    updated_at INTEGER NOT NULL,
    CHECK ((work_id IS NULL) <> (remote_id IS NULL)),
    CHECK ((tracker IS NULL) = (remote_id IS NULL))
) STRICT;
CREATE UNIQUE INDEX track_prefs_work ON track_prefs (work_id) WHERE work_id IS NOT NULL;
CREATE UNIQUE INDEX track_prefs_remote ON track_prefs (tracker, remote_id)
    WHERE remote_id IS NOT NULL;
";

/// Version 10: the tracker entry each streamed episode is of (ADR 0026).
///
/// - `download_files.remote_id` is the entry, on the download's tracker
///   (`downloads.tracker`), that a video is an episode of, as the file
///   selection matched it on the season chain: a batch of two seasons
///   picked from the first season's page has videos of both entries, and
///   a video added from the second season's page is that season's. Only
///   on a video; `NULL` for one recorded before this version, which is
///   taken for the download's own entry, as before.
const V10: &str = r"
ALTER TABLE download_files ADD COLUMN remote_id TEXT
    CHECK (remote_id IS NULL OR (length(remote_id) BETWEEN 1 AND 256 AND role = 'video'));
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
    M::up(V9).foreign_key_check(),
    M::up(V10),
];

/// Every migration, oldest first.
pub const MIGRATIONS: Migrations<'static> = Migrations::from_slice(LIST);

/// The schema version a fully migrated database has.
pub const LATEST: usize = LIST.len();

#[cfg(test)]
mod tests {
    use rusqlite::OptionalExtension;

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
    /// that has read, synced, edited its entries and met a conflict would
    /// have.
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
             INSERT INTO remote_lists VALUES ('t', 'a', '[]', 170);
             INSERT INTO entry_edits (tracker, owner, remote_kind, remote_id, field, value,
                                      base, not_before, cause, enqueued_at, attempts,
                                      last_error)
                 VALUES ('t', 'a', 'manga', '101', 'score', 'c:point100:850', 'c:point100:800',
                         NULL, NULL, 180, 0, NULL),
                        ('t', 'a', 'manga', '101', 'completed', 'd:2026-12-01', 'd:', NULL,
                         'status', 181, 1, 'timed out'),
                        ('t', 'a', 'manga', '102', 'delete', 'b:1', 'b:0', 300, NULL, 182, 0,
                         NULL);
             INSERT INTO entry_conflicts (tracker, owner, remote_kind, remote_id, field, base,
                                          local, local_at, remote, remote_entry, remote_at)
                 VALUES ('t', 'a', 'anime', '201', 'notes', 't:', 't:mine', 190, 't:theirs',
                         NULL, 191);",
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
            "entry_edits",
            "entry_conflicts",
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

    /// A version 8 database with one queued download of two files. It
    /// stays at version 8: the statements below write whole rows of that
    /// version.
    fn v8_with_a_download() -> rusqlite::Connection {
        let mut conn = realistic_v7();
        Migrations::from_slice(&LIST[..8])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO downloads (id, info_hash, kind, name, magnet, release_title, work_id,
                                    state, added_at)
                 VALUES (1, zeroblob(20), 'manga', 'Example Series v01', 'magnet:?xt=urn:btih:00',
                         'Example Series v01', 1, 'queued', 200);
             INSERT INTO download_files (download_id, kind, file_index, rel_path, size,
                                         selected, volume_from, volume_to, status)
                 VALUES (1, 'manga', 0, x'61', 5, 1, 1000, 1000, 'pending'),
                        (1, 'manga', 1, x'62', 5, 0, NULL, NULL, 'skipped');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn the_version_8_schema_refuses_what_a_download_cannot_be() {
        let conn = v8_with_a_download();
        let file =
            |values: &str| format!("INSERT INTO download_files VALUES (1, 'manga', {values})");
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
            // file marked skipped, a placed file without its path or its
            // identity, a path without placement, an intent on a file that
            // is not pending, a duplicate index, a duplicate path, a
            // download that does not exist, and a kind other than the
            // download's.
            file("5, x'71', 1, 1, 2000, 1000, 'pending', NULL, NULL, NULL, NULL"),
            file("5, x'71', 1, 1, 1000, NULL, 'pending', NULL, NULL, NULL, NULL"),
            file("5, x'71', 1, 1, NULL, NULL, 'skipped', NULL, NULL, NULL, NULL"),
            file("5, x'71', 1, 1, NULL, NULL, 'placed', NULL, NULL, NULL, NULL"),
            file("5, x'71', 1, 1, NULL, NULL, 'placed', NULL, x'70', NULL, zeroblob(32)"),
            file("5, x'71', 1, 1, NULL, NULL, 'placed', NULL, x'70', 1, NULL"),
            file("5, x'71', 1, 1, NULL, NULL, 'pending', NULL, x'70', NULL, NULL"),
            file("5, x'71', 1, 0, NULL, NULL, 'skipped', x'70', NULL, NULL, NULL"),
            file("0, x'71', 1, 1, NULL, NULL, 'pending', NULL, NULL, NULL, NULL"),
            file("5, x'61', 1, 1, NULL, NULL, 'pending', NULL, NULL, NULL, NULL"),
            "INSERT INTO download_files VALUES
                 (9, 'manga', 0, x'61', 1, 1, NULL, NULL, 'pending', NULL, NULL, NULL, NULL)"
                .to_owned(),
            "INSERT INTO download_files VALUES
                 (1, 'anime', 5, x'71', 1, 1, NULL, NULL, 'pending', NULL, NULL, NULL, NULL)"
                .to_owned(),
        ];
        for sql in &bad {
            assert!(conn.execute(sql, []).is_err(), "refused: {sql}");
        }
        // Removing the work keeps the download.
        conn.execute("DELETE FROM works WHERE id = 1", []).unwrap();
        let work: Option<i64> = conn
            .query_row("SELECT work_id FROM downloads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(work, None);
    }

    #[test]
    fn the_version_8_schema_keeps_placed_records_while_a_download_lives() {
        let conn = v8_with_a_download();

        // A placed file keeps its record while its download is live.
        conn.execute(
            "UPDATE download_files SET status = 'placed', placed_path = x'70',
                 placed_modified = 1, placed_hash = zeroblob(32) WHERE file_index = 0",
            [],
        )
        .unwrap();
        for sql in [
            "UPDATE download_files SET status = 'unreadable', placed_path = NULL,
                 placed_modified = NULL, placed_hash = NULL WHERE file_index = 0",
            "UPDATE download_files SET placed_path = x'71' WHERE file_index = 0",
            "UPDATE download_files SET placed_hash = randomblob(32) WHERE file_index = 0",
            "UPDATE download_files SET rel_path = x'63' WHERE file_index = 0",
            "DELETE FROM download_files WHERE file_index = 0",
            // Nor is a live download deleted, which would take it along.
            "DELETE FROM downloads",
            // Nor does another file of the same kind hold its path, even
            // as an intent.
            "UPDATE download_files SET intent_path = x'70' WHERE file_index = 1",
        ] {
            assert!(conn.execute(sql, []).is_err(), "refused: {sql}");
        }
        // Another torrent of the other kind may use the same path.
        conn.execute_batch(
            "INSERT INTO downloads (id, info_hash, kind, name, magnet, release_title, state,
                                    added_at)
                 VALUES (2, randomblob(20), 'anime', 'n', 'm', 'r', 'queued', 1);
             INSERT INTO download_files VALUES
                 (2, 'anime', 0, x'61', 1, 1, NULL, NULL, 'pending', x'70', NULL, NULL, NULL);",
        )
        .unwrap();
        // Removed, the torrent may be added again, and the removed row
        // stays removed.
        conn.execute("UPDATE downloads SET state = 'removed' WHERE id = 1", [])
            .unwrap();
        conn.execute(
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at)
                 VALUES (zeroblob(20), 'manga', 'n', 'm', 'r', 'queued', 1)",
            [],
        )
        .unwrap();
        assert!(
            conn.execute("UPDATE downloads SET state = 'queued' WHERE id = 1", [])
                .is_err()
        );
        // Removing the download takes its files with it.
        conn.execute("DELETE FROM downloads WHERE id = 1", [])
            .unwrap();
        let files: i64 = conn
            .query_row(
                "SELECT count(*) FROM download_files WHERE download_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(files, 0);
        // Work folders are recorded once per kind, root and path.
        conn.execute_batch(
            "INSERT INTO download_folders VALUES ('manga', x'2f', x'45', 1),
                                                 ('anime', x'2f', x'45', 1),
                                                 ('manga', x'2f6d', x'45', 1);",
        )
        .unwrap();
        for sql in [
            "INSERT INTO download_folders VALUES ('manga', x'2f', x'45', 2)",
            "INSERT INTO download_folders VALUES ('book', x'2f', x'46', 2)",
            "INSERT INTO download_folders VALUES ('manga', x'2f', x'', 2)",
            "INSERT INTO download_folders VALUES ('manga', x'', x'47', 2)",
        ] {
            assert!(conn.execute(sql, []).is_err(), "refused: {sql}");
        }
    }

    /// A version 8 database with something in every table: the version 7
    /// rows, a manga download with a placed file, an anime download whose
    /// files have volumes (as M2 parsed every name as manga), a removed
    /// download and a recorded work folder.
    fn realistic_v8() -> rusqlite::Connection {
        let conn = v8_with_a_download();
        conn.execute_batch(
            "UPDATE download_files SET status = 'placed', placed_path = x'70',
                 placed_modified = 1, placed_hash = zeroblob(32)
             WHERE download_id = 1 AND file_index = 0;
             INSERT INTO downloads (id, info_hash, kind, name, magnet, release_title, tracker,
                                    remote_id, state, added_at)
                 VALUES (2, randomblob(20), 'anime', 'Example Show 01-02',
                         'magnet:?xt=urn:btih:02', 'Example Show 01-02', 't', '201',
                         'downloading', 210),
                        (3, randomblob(32), 'manga', 'Old', 'magnet:?xt=urn:btih:03', 'Old',
                         NULL, NULL, 'removed', 220);
             INSERT INTO download_files (download_id, kind, file_index, rel_path, size,
                                         selected, volume_from, volume_to, status)
                 VALUES (2, 'anime', 0, x'6531', 9, 1, 1000, 1000, 'pending'),
                        (2, 'anime', 1, x'6532', 9, 1, NULL, NULL, 'pending');
             INSERT INTO download_folders VALUES ('manga', x'2f6d', x'45', 230);",
        )
        .unwrap();
        conn
    }

    /// Row counts of every table that existed at version 8.
    fn counts_v8(conn: &rusqlite::Connection) -> Vec<(&'static str, i64)> {
        let mut all = counts(conn);
        for t in ["downloads", "download_files", "download_folders"] {
            let n = conn
                .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
                .unwrap();
            all.push((t, n));
        }
        all
    }

    #[test]
    fn a_version_8_database_gains_episodes_and_keeps_every_row() {
        let mut conn = realistic_v8();
        let before = counts_v8(&conn);
        assert!(before.iter().all(|&(_, n)| n > 0), "{before:?}");
        let files = |conn: &rusqlite::Connection| -> Vec<(i64, i64, String, Option<Vec<u8>>)> {
            conn.prepare(
                "SELECT download_id, file_index, status, placed_path FROM download_files
                 ORDER BY download_id, file_index",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        let files_before = files(&conn);
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usize::try_from(version).unwrap(), LATEST);
        assert_eq!(counts_v8(&conn), before, "every row stays");
        assert_eq!(files(&conn), files_before, "files keep their records");
        let schemes: Vec<i64> = conn
            .prepare("SELECT hash_scheme FROM chapters ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            schemes,
            [1, 1, 1],
            "every chapter so far hashed whole files"
        );
        let purposes: Vec<String> = conn
            .prepare("SELECT purpose FROM downloads ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(purposes, ["download"; 3]);
        let volumes: Vec<(i64, Option<i64>)> = conn
            .prepare(
                "SELECT download_id, volume_from FROM download_files WHERE selected = 1
                 ORDER BY download_id, file_index",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            volumes,
            [(1, Some(1000)), (2, None), (2, None)],
            "a manga file keeps its volume, an anime file loses its manga reading"
        );
        let positions: i64 = conn
            .query_row(
                "SELECT count(*) FROM chapter_progress WHERE position_ms IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(positions, 0);
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok, "ok");
        let fk: Option<String> = conn
            .query_row("PRAGMA foreign_key_check", [], |r| r.get(0))
            .optional()
            .unwrap();
        assert_eq!(fk, None);
    }

    /// A migrated database with an anime episode and an anime download
    /// of a video, its subtitles and a font.
    fn v9_with_episodes() -> rusqlite::Connection {
        let mut conn = realistic_v8();
        MIGRATIONS.to_latest(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO chapters (id, work_id, number, path, size, modified, hash, hash_scheme,
                                   season)
                 VALUES (4, 3, 1000, x'53652f3031', 40, 4, randomblob(32), 2, 1);
             INSERT INTO chapter_progress (chapter_id, page, completed, updated_at,
                                           completed_at, position_ms, duration_ms)
                 VALUES (4, 0, 0, 300, NULL, 1000, 1440000);
             INSERT INTO chapter_companions VALUES (4, x'53652f30312e617373', 'subtitle', 'eng',
                                                    'Signs');
             INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                         status, role, companion_of, season, episode_from,
                                         episode_to, position_ms, duration_ms, watched_at,
                                         last_played_at)
                 VALUES (2, 'anime', 2, x'6533', 9, 1, 'pending', 'video', NULL, 1, 3000, 3000,
                         5, 10, NULL, 400),
                        (2, 'anime', 3, x'6534', 9, 1, 'pending', 'subtitle', 2, NULL, 3000,
                         3000, NULL, NULL, NULL, NULL),
                        (2, 'anime', 4, x'6535', 9, 1, 'pending', 'font', 2, NULL, NULL, NULL,
                         NULL, NULL, NULL, NULL);
             INSERT INTO downloads (id, info_hash, kind, name, magnet, release_title, state,
                                    added_at, purpose)
                 VALUES (4, randomblob(20), 'anime', 'Example Show 05', 'magnet:?xt=urn:btih:04',
                         'Example Show 05', 'downloading', 240, 'cache');
             INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                         status, role)
                 VALUES (4, 'anime', 0, x'6635', 9, 1, 'pending', 'video');
             INSERT INTO track_prefs (work_id, audio_lang, sub_lang, subs_on, updated_at)
                 VALUES (3, 'jpn', 'eng', 1, 500);
             INSERT INTO track_prefs (tracker, remote_id, subs_on, updated_at)
                 VALUES ('t', '201', 0, 510);",
        )
        .unwrap();
        conn
    }

    /// Runs `sql` and checks SQLite refused it for the reason `needle`
    /// names, so a statement that fails for another reason (a typo, a
    /// column count) does not pass for a refusal.
    fn refused(conn: &rusqlite::Connection, sql: &str, needle: &str) {
        let err = conn
            .execute_batch(sql)
            .expect_err(&format!("accepted: {sql}"));
        let text = err.to_string();
        assert!(
            text.contains(needle),
            "{sql}\nfailed with {text:?}, not {needle:?}"
        );
    }

    #[test]
    fn the_version_9_schema_refuses_what_an_episode_cannot_be() {
        let conn = v9_with_episodes();
        let chapter = |cols: &str, values: &str| {
            format!(
                "INSERT INTO chapters (work_id, number, path, size, modified, hash {cols})
                 VALUES (3, 2000, x'6e', 1, 1, zeroblob(32) {values})"
            )
        };
        refused(&conn, &chapter(", hash_scheme", ", 3"), "hash_scheme IN");
        refused(&conn, &chapter(", hash_scheme", ", NULL"), "NOT NULL");
        refused(&conn, &chapter(", season", ", -1"), "season >= 0");

        let progress =
            |sets: &str| format!("UPDATE chapter_progress SET {sets} WHERE chapter_id = 4");
        let both = "(duration_ms IS NULL) = (position_ms IS NULL)";
        refused(&conn, &progress("duration_ms = NULL"), both);
        refused(&conn, &progress("position_ms = NULL"), both);
        refused(
            &conn,
            &progress("position_ms = 1440001"),
            "position_ms <= duration_ms",
        );
        refused(
            &conn,
            &progress("duration_ms = 0, position_ms = 0"),
            "duration_ms BETWEEN",
        );
        refused(
            &conn,
            &progress("duration_ms = 172800001"),
            "duration_ms BETWEEN",
        );
        refused(&conn, &progress("position_ms = -1"), "position_ms >= 0");
        // Played time: never negative, never past the duration, and only
        // with one.
        refused(&conn, &progress("played_ms = -1"), "played_ms >= 0");
        refused(
            &conn,
            &progress("played_ms = 1440001"),
            "played_ms <= duration_ms",
        );
        refused(
            &conn,
            &progress("position_ms = NULL, duration_ms = NULL, played_ms = 1"),
            "duration_ms IS NOT NULL",
        );
        conn.execute_batch(&progress("played_ms = 1440000"))
            .unwrap();

        let companion = |values: &str| format!("INSERT INTO chapter_companions VALUES ({values})");
        refused(&conn, &companion("4, x'6d', 'font', NULL, NULL"), "role IN");
        refused(
            &conn,
            &companion("4, x'', 'audio', NULL, NULL"),
            "length(path)",
        );
        refused(
            &conn,
            &companion("4, x'6d', 'audio', 'abcdefghijklmnopq', NULL"),
            "length(language)",
        );
        refused(
            &conn,
            &format!(
                "INSERT INTO chapter_companions VALUES (4, x'6d', 'audio', NULL, '{}')",
                "l".repeat(129)
            ),
            "length(label)",
        );
        refused(
            &conn,
            &companion("4, x'53652f30312e617373', 'audio', NULL, NULL"),
            "UNIQUE",
        );
        refused(
            &conn,
            &companion("99, x'6d', 'audio', NULL, NULL"),
            "FOREIGN KEY",
        );

        // Deleting the episode takes its companions along.
        conn.execute("DELETE FROM chapters WHERE id = 4", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM chapter_companions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    /// An insert of file 9 of the anime download 2 with `cols` set to
    /// `values`.
    fn anime_file(cols: &str, values: &str) -> String {
        format!(
            "INSERT INTO download_files (download_id, kind, file_index, rel_path, size,
                                         selected, status {cols})
             VALUES (2, 'anime', 9, x'7a', 1, 1, 'pending' {values})"
        )
    }

    #[test]
    fn the_version_9_schema_refuses_what_an_anime_file_cannot_be() {
        let conn = v9_with_episodes();
        let anime = anime_file;
        let manga = |cols: &str, values: &str| {
            format!(
                "INSERT INTO download_files (download_id, kind, file_index, rel_path, size,
                                             selected, status {cols})
                 VALUES (1, 'manga', 9, x'7a', 1, 1, 'pending' {values})"
            )
        };
        let only_manga = "only a manga file has volumes";
        // Each anime field only on anime files; volumes only on manga ones.
        refused(&conn, &manga(", role", ", 'video'"), "kind = 'anime'");
        refused(&conn, &manga(", season", ", 1"), "kind = 'anime'");
        refused(
            &conn,
            &manga(", episode_from, episode_to", ", 1000, 1000"),
            "kind = 'anime'",
        );
        refused(
            &conn,
            &anime(", volume_from, volume_to", ", 1000, 1000"),
            only_manga,
        );
        refused(
            &conn,
            "UPDATE download_files SET volume_from = 1000, volume_to = 1000
             WHERE download_id = 2 AND file_index = 0",
            only_manga,
        );
        // Values out of their sets and ranges.
        refused(&conn, &anime(", role", ", 'poster'"), "role IN");
        refused(&conn, &anime(", season", ", -1"), "season >= 0");
        refused(
            &conn,
            &anime(", episode_from, episode_to", ", -1, 0"),
            "episode_from >= 0",
        );
        // Episodes both or neither, never backwards.
        let range = "(episode_to IS NULL) = (episode_from IS NULL)";
        refused(&conn, &anime(", episode_from", ", 1000"), range);
        refused(&conn, &anime(", episode_to", ", 1000"), range);
        refused(
            &conn,
            &anime(", episode_from, episode_to", ", 2000, 1000"),
            "episode_to >= episode_from",
        );
    }

    #[test]
    fn the_version_9_schema_refuses_what_a_companion_cannot_be() {
        let conn = v9_with_episodes();
        let anime = anime_file;
        let companion = "a companion goes with a video of the same download";
        // Companions: of a subtitle, audio or font file, never of itself,
        // and naming a video of the same download.
        refused(
            &conn,
            &anime(", role, companion_of", ", 'video', 2"),
            "role IN ('subtitle'",
        );
        refused(
            &conn,
            &anime(", role, companion_of", ", 'other', 2"),
            "role IN ('subtitle'",
        );
        refused(
            &conn,
            &anime(", role, companion_of", ", 'subtitle', 9"),
            companion,
        );
        refused(
            &conn,
            &anime(", role, companion_of", ", 'subtitle', 3"),
            companion,
        );
        refused(
            &conn,
            &anime(", role, companion_of", ", 'subtitle', 7"),
            companion,
        );
        refused(
            &conn,
            "INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                         status, role, companion_of)
                 VALUES (4, 'anime', 1, x'7a', 1, 1, 'pending', 'subtitle', 2)",
            companion,
        );
        refused(
            &conn,
            "UPDATE download_files SET companion_of = 4 WHERE download_id = 2 AND file_index = 3",
            companion,
        );
        refused(
            &conn,
            "UPDATE download_files SET role = 'other' WHERE download_id = 2 AND file_index = 2",
            "a video with companions stays a video",
        );
        refused(
            &conn,
            "UPDATE download_files SET file_index = 8 WHERE download_id = 2 AND file_index = 2",
            "a video with companions stays a video",
        );
    }

    #[test]
    fn the_version_9_schema_refuses_what_playback_of_a_file_cannot_be() {
        let conn = v9_with_episodes();
        let anime = anime_file;
        // Playback only on a video, with its duration and when it was
        // played, the position never past the end.
        refused(
            &conn,
            &anime(
                ", role, position_ms, duration_ms, last_played_at",
                ", 'subtitle', 1, 2, 3",
            ),
            "role = 'video'",
        );
        refused(
            &conn,
            &anime(", role, watched_at, last_played_at", ", 'audio', 1, 1"),
            "role = 'video'",
        );
        refused(
            &conn,
            &anime(", role, last_played_at", ", 'font', 1"),
            "role = 'video'",
        );
        refused(
            &conn,
            &anime(", role, position_ms, last_played_at", ", 'video', 1, 3"),
            "(duration_ms IS NULL) = (position_ms IS NULL)",
        );
        refused(
            &conn,
            &anime(
                ", role, position_ms, duration_ms, last_played_at",
                ", 'video', 3, 2, 3",
            ),
            "position_ms <= duration_ms",
        );
        refused(
            &conn,
            &anime(
                ", role, position_ms, duration_ms, last_played_at",
                ", 'video', 0, 0, 3",
            ),
            "duration_ms BETWEEN",
        );
        refused(
            &conn,
            &anime(
                ", role, position_ms, duration_ms, last_played_at",
                ", 'video', 0, 172800001, 3",
            ),
            "duration_ms BETWEEN",
        );
        refused(
            &conn,
            &anime(
                ", role, position_ms, duration_ms, last_played_at",
                ", 'video', -1, 2, 3",
            ),
            "position_ms >= 0",
        );
        refused(
            &conn,
            &anime(", role, position_ms, duration_ms", ", 'video', 1, 2"),
            "last_played_at IS NOT NULL",
        );

        refused(
            &conn,
            &anime(", role, watched_at", ", 'video', 1"),
            "last_played_at IS NOT NULL",
        );
        // What is accepted: a video with everything, and its subtitles.
        conn.execute_batch(&format!(
            "{};
             INSERT INTO download_files (download_id, kind, file_index, rel_path, size,
                                         selected, status, role, companion_of)
                 VALUES (2, 'anime', 10, x'7a32', 1, 1, 'pending', 'subtitle', 9);",
            anime(
                ", role, season, episode_from, episode_to, position_ms, duration_ms, watched_at,
                   last_played_at",
                ", 'video', 0, 0, 1500, 10, 10, 20, 20"
            )
        ))
        .unwrap();
        // A file list is replaced whole, videos and companions together.
        conn.execute("DELETE FROM download_files WHERE download_id = 2", [])
            .unwrap();
    }

    #[test]
    fn the_version_9_schema_refuses_played_time_a_file_cannot_have() {
        let conn = v9_with_episodes();
        let anime = anime_file;
        let played = ", role, position_ms, duration_ms, played_ms, last_played_at";
        refused(
            &conn,
            &anime(played, ", 'video', 1, 2, 3, 3"),
            "played_ms <= duration_ms",
        );
        refused(
            &conn,
            &anime(played, ", 'video', 1, 2, -1, 3"),
            "played_ms >= 0",
        );
        refused(
            &conn,
            &anime(", role, played_ms, last_played_at", ", 'video', 1, 3"),
            "duration_ms IS NOT NULL",
        );
        conn.execute_batch(&anime(played, ", 'video', 1, 2, 2, 3"))
            .unwrap();
    }

    #[test]
    fn the_version_9_schema_keeps_cached_streams_out_of_the_library() {
        let conn = v9_with_episodes();
        let cache = "a cached file is never placed";
        refused(
            &conn,
            "UPDATE downloads SET purpose = 'stream' WHERE id = 4",
            "purpose IN",
        );
        refused(
            &conn,
            "INSERT INTO downloads (info_hash, kind, name, magnet, release_title, state, added_at,
                                    purpose)
                 VALUES (randomblob(20), 'manga', 'n', 'm', 'r', 'queued', 1, 'cache')",
            "kind = 'anime'",
        );
        refused(
            &conn,
            "UPDATE downloads SET purpose = 'cache' WHERE id = 2",
            "a download never becomes a cached stream",
        );
        refused(
            &conn,
            "UPDATE download_files SET intent_path = x'71' WHERE download_id = 4",
            cache,
        );
        refused(
            &conn,
            "UPDATE download_files SET status = 'placed', placed_path = x'71',
                 placed_modified = 1, placed_hash = zeroblob(32) WHERE download_id = 4",
            cache,
        );
        refused(
            &conn,
            "INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                         status, intent_path, role)
                 VALUES (4, 'anime', 1, x'71', 1, 1, 'pending', x'71', 'video')",
            cache,
        );
        // Promoted, it is a download like any other and may be placed.
        conn.execute_batch(
            "UPDATE downloads SET purpose = 'download' WHERE id = 4;
             UPDATE download_files SET intent_path = x'71' WHERE download_id = 4;",
        )
        .unwrap();
        refused(
            &conn,
            "UPDATE downloads SET purpose = 'cache' WHERE id = 4",
            "a download never becomes a cached stream",
        );
    }

    #[test]
    fn the_version_9_schema_refuses_what_track_choices_cannot_be() {
        let conn = v9_with_episodes();
        let row = |cols: &str, values: &str| {
            format!("INSERT INTO track_prefs (subs_on, updated_at {cols}) VALUES (1, 1 {values})")
        };
        let owner = "(work_id IS NULL) <> (remote_id IS NULL)";
        refused(
            &conn,
            &row(", work_id, tracker, remote_id", ", 1, 't', '9'"),
            owner,
        );
        refused(&conn, &row("", ""), owner);
        refused(
            &conn,
            &row(", work_id, tracker", ", 1, 't'"),
            "(tracker IS NULL) = (remote_id IS NULL)",
        );
        refused(
            &conn,
            &row(", remote_id", ", '9'"),
            "(tracker IS NULL) = (remote_id IS NULL)",
        );
        refused(&conn, &row(", work_id", ", 3"), "UNIQUE");
        refused(
            &conn,
            &row(", tracker, remote_id", ", 't', '201'"),
            "UNIQUE",
        );
        refused(&conn, &row(", work_id", ", 99"), "FOREIGN KEY");
        refused(
            &conn,
            &row(", work_id, audio_lang", ", 1, ''"),
            "length(audio_lang)",
        );
        refused(
            &conn,
            &row(", work_id, sub_lang", ", 1, 'abcdefghijklmnopq'"),
            "length(sub_lang)",
        );
        refused(
            &conn,
            &row(
                ", work_id, audio_name",
                &format!(", 1, '{}'", "a".repeat(129)),
            ),
            "length(audio_name)",
        );
        refused(
            &conn,
            &row(", work_id, sub_name", ", 1, ''"),
            "length(sub_name)",
        );
        refused(
            &conn,
            &row(", tracker, remote_id", ", '', '9'"),
            "length(tracker)",
        );
        refused(
            &conn,
            &row(", tracker, remote_id", ", 't', ''"),
            "length(remote_id)",
        );
        refused(
            &conn,
            "INSERT INTO track_prefs (work_id, subs_on, updated_at) VALUES (1, 2, 1)",
            "subs_on IN",
        );
        // The same remote id on another tracker is another owner, and a
        // work's choices go with it.
        conn.execute_batch(&row(", tracker, remote_id", ", 'u', '201'"))
            .unwrap();
        conn.execute("DELETE FROM works WHERE id = 3", []).unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT count(*) FROM track_prefs WHERE work_id IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_version_9_database_gains_file_entries_and_keeps_its_files() {
        let mut conn = realistic_v8();
        Migrations::from_slice(&LIST[..9])
            .to_latest(&mut conn)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO download_files (download_id, kind, file_index, rel_path, size, selected,
                                         status, role, season, episode_from, episode_to)
                 VALUES (2, 'anime', 2, x'6533', 9, 1, 'pending', 'video', 2, 4000, 4000);",
        )
        .unwrap();
        let files = |conn: &rusqlite::Connection| -> i64 {
            conn.query_row("SELECT count(*) FROM download_files", [], |r| r.get(0))
                .unwrap()
        };
        let before = files(&conn);
        MIGRATIONS.to_latest(&mut conn).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usize::try_from(version).unwrap(), LATEST);
        assert_eq!(files(&conn), before, "every file stays");
        let entry: Option<String> = conn
            .query_row(
                "SELECT remote_id FROM download_files WHERE download_id = 2 AND file_index = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(entry, None, "taken for the download's own entry");
    }

    #[test]
    fn the_version_10_schema_refuses_an_entry_a_file_cannot_have() {
        let conn = v9_with_episodes();
        let set = |value: &str, index: u32| {
            format!(
                "UPDATE download_files SET remote_id = {value}
                 WHERE download_id = 2 AND file_index = {index}"
            )
        };
        conn.execute_batch(&set("'201'", 2)).unwrap();
        refused(&conn, &set("'201'", 3), "role = 'video'");
        refused(&conn, &set("''", 2), "length(remote_id)");
        refused(
            &conn,
            &set(&format!("'{}'", "1".repeat(257)), 2),
            "length(remote_id)",
        );
    }
}
