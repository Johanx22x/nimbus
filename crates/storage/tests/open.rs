// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opening the database: migrations, persistence and clear errors for
//! damaged, locked or newer databases.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{Fixture, at, sample};
use rusqlite::Connection;
use storage::{Error, Options, Store};

fn quick() -> Options {
    Options {
        busy_timeout: Duration::from_millis(200),
        ..Options::default()
    }
}

#[test]
fn migrates_an_empty_database_to_the_latest_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("new")
        .join("deeper")
        .join("library.sqlite3");
    let store = Store::open(&path).unwrap();
    assert!(path.exists());
    store.check_integrity().unwrap();
    drop(store);

    let conn = Connection::open(&path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 10);
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'works_fts_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        tables,
        [
            "auto_link_off",
            "chapter_companions",
            "chapter_progress",
            "chapters",
            "download_files",
            "download_folders",
            "downloads",
            "entry_conflicts",
            "entry_edits",
            "folders",
            "outbox",
            "remote_lists",
            "sqlite_sequence",
            "sync_conflicts",
            "track_prefs",
            "tracker_links",
            "tracker_state",
            "volumes",
            "works",
            "works_fts"
        ]
    );
}

#[test]
fn data_survives_reopening() {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(&common::abs("/lib")), at(1))
        .unwrap();
    let path = f.db_path();
    let Fixture { store, dir } = f;
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.works(None).unwrap().len(), 2);
    assert_eq!(store.search("example", 5).unwrap().len(), 1);
    drop(dir);
}

#[test]
fn a_sign_out_note_survives_reopening_and_is_per_tracker() {
    let f = Fixture::new();
    let one = domain::tracker::TrackerKey::new("one").unwrap();
    let two = domain::tracker::TrackerKey::new("two").unwrap();
    assert!(!f.store.signed_out(&one).unwrap(), "no record means no");
    f.store.set_signed_out(&one, true).unwrap();
    let path = f.db_path();
    let Fixture { store, dir } = f;
    drop(store);
    let store = Store::open(&path).unwrap();
    assert!(store.signed_out(&one).unwrap());
    assert!(!store.signed_out(&two).unwrap());
    store.set_signed_out(&one, false).unwrap();
    assert!(!store.signed_out(&one).unwrap());
    drop(dir);
}

#[test]
fn a_file_that_is_not_a_database_is_reported_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let garbage: Vec<u8> = (0..16_384u32)
        .map(|i| (i * 7 + 3).to_le_bytes()[0])
        .collect();
    std::fs::write(&path, garbage).unwrap();
    let err = Store::open(&path).unwrap_err();
    assert!(matches!(err, Error::Corrupt { .. }), "{err:?}");
    let message = err.to_string();
    assert!(message.contains(&path.display().to_string()), "{message}");
}

#[test]
fn damaged_pages_are_reported_as_corrupt() {
    let f = Fixture::new();
    // Enough rows to span many pages.
    for i in 0..20 {
        f.store
            .upsert_library(sample(&common::abs("/lib").join(i.to_string())), at(1))
            .unwrap();
    }
    let path = f.db_path();
    let Fixture { store, dir } = f;
    drop(store);
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 8192, "database too small to damage");
    // Keep the header page; overwrite the rest.
    for (i, b) in bytes.iter_mut().enumerate().skip(4096) {
        *b = (i % 251).to_le_bytes()[0];
    }
    std::fs::write(&path, bytes).unwrap();

    // Opening may already fail; if not, reading or checking must.
    let outcome = Store::open(&path).and_then(|store| {
        store.works(None)?;
        store.search("example", 5)?;
        store.check_integrity()
    });
    let err = outcome.unwrap_err();
    assert!(matches!(err, Error::Corrupt { .. }), "{err:?}");
    drop(dir);
}

#[test]
fn a_database_locked_by_another_process_gives_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    // A brand-new database held exclusively, before it is in WAL mode.
    let holder = Connection::open(&path).unwrap();
    holder
        .execute_batch("BEGIN EXCLUSIVE; CREATE TABLE other (x);")
        .unwrap();
    let start = Instant::now();
    let err = Store::open_with(&path, quick()).unwrap_err();
    assert!(matches!(err, Error::Locked { .. }), "{err:?}");
    assert!(start.elapsed() < Duration::from_secs(5), "waited too long");
    assert!(err.to_string().contains("locked"), "{err}");
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    Store::open_with(&path, quick()).unwrap();
}

#[test]
fn writes_blocked_by_another_writer_fail_cleanly_and_reads_go_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let store = Store::open_with(&path, quick()).unwrap();
    store
        .upsert_library(sample(&common::abs("/lib")), at(1))
        .unwrap();

    let holder = Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let err = store
        .upsert_library(sample(&common::abs("/lib2")), at(2))
        .unwrap_err();
    assert!(matches!(err, Error::Locked { .. }), "{err:?}");
    // WAL: readers are not blocked by the other writer.
    assert_eq!(store.works(None).unwrap().len(), 2);
    holder.execute_batch("ROLLBACK").unwrap();

    // The writer thread survived the error.
    store
        .upsert_library(sample(&common::abs("/lib2")), at(3))
        .unwrap();
    assert_eq!(store.works(None).unwrap().len(), 4);
}

#[test]
fn a_database_from_a_newer_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    drop(Store::open(&path).unwrap());
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    let err = Store::open(&path).unwrap_err();
    assert!(
        matches!(
            err,
            Error::TooNew {
                found: 99,
                supported: 10,
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn the_default_path_is_in_the_app_data_directory() {
    let Ok(path) = Store::default_path() else {
        return; // No home directory on this machine: nothing to check.
    };
    // `~/.local/share/<binary>`, or `%LOCALAPPDATA%\<name>\data`.
    let expected = if cfg!(unix) {
        Path::new(domain::product::BINARY).join("library.sqlite3")
    } else {
        Path::new(domain::product::NAME)
            .join("data")
            .join("library.sqlite3")
    };
    assert!(path.ends_with(&expected), "{}", path.display());
    assert!(path.is_absolute());
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The database holds the account's lists and reading: only its owner
/// may read it. The test cannot change the process umask (no unsafe
/// code), so it covers both a fresh folder under whatever umask runs it
/// and files an older run left at 0644 in a 0755 folder, as umask 022
/// makes them.
#[cfg(unix)]
#[test]
fn the_database_and_its_folder_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data").join("library.sqlite3");
    let store = Store::open(&path).unwrap();
    store.check_integrity().unwrap();
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&path), 0o600);
    drop(store);

    let set = |p: &std::path::Path, m: u32| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    };
    set(path.parent().unwrap(), 0o755);
    set(&path, 0o644);
    let wal = path.with_file_name("library.sqlite3-wal");
    std::fs::write(&wal, b"").unwrap();
    set(&wal, 0o644);
    let store = Store::open(&path).unwrap();
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&wal), 0o600);
    let shm = path.with_file_name("library.sqlite3-shm");
    if shm.exists() {
        assert_eq!(mode(&shm), 0o600);
    }
    drop(store);
}
