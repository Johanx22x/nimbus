// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rusqlite::Connection;

use super::*;

fn dirs(root: &Path, name: &str) -> Dirs {
    Dirs {
        config: root.join("config").join(name),
        data: root.join("data").join(name),
        cache: root.join("cache").join(name),
    }
}

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A profile under the old name. The returned connection keeps the
/// database open with rows only in its WAL, as a crash would leave it.
fn profile(old: &Dirs) -> Connection {
    write(
        &old.config.join("settings.toml"),
        "language = \"es\"\n",
        0o600,
    );
    write(
        &old.config.join("feeds.toml"),
        "[[feed]]\nname = \"x\"\n",
        0o600,
    );
    write(&old.data.join("backups/list-1.json"), "{}", 0o600);
    write(
        &old.data.join("library.sqlite3.bak-1"),
        "an old copy",
        0o600,
    );
    write(&old.cache.join("covers/a.jpg"), "jpeg", 0o644);
    write(&old.cache.join("stream/state"), "engine", 0o600);
    let db = Connection::open(old.data.join(DATABASE)).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE t (n INTEGER);
         INSERT INTO t VALUES (1), (2), (3);",
    )
    .unwrap();
    db
}

fn rows(db: &Path) -> Vec<i64> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT n FROM t ORDER BY n").unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn fail_commit(_: &Path) -> io::Result<()> {
    Err(io::Error::other("injected crash before the rename"))
}

fn cross_device(from: &Path, to: &Path) -> io::Result<()> {
    if from.ends_with("cache/old") {
        return Err(io::Error::from_raw_os_error(
            rustix::io::Errno::XDEV.raw_os_error(),
        ));
    }
    rename_noreplace(from, to)
}

const COPIED: Report = Report {
    config: Step::Copied,
    data: Step::Copied,
    cache: Step::Moved,
};

#[test]
fn an_old_profile_is_copied_and_its_cache_moved() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    let writer = profile(&old);
    assert!(
        fs::metadata(old.data.join("library.sqlite3-wal"))
            .unwrap()
            .len()
            > 0
    );

    let outcome = folders(&old, &new, &Seams::default()).unwrap();
    assert_eq!(outcome, Outcome::Migrated(COPIED));

    for file in ["settings.toml", "feeds.toml"] {
        assert_eq!(
            fs::read(new.config.join(file)).unwrap(),
            fs::read(old.config.join(file)).unwrap()
        );
        assert_eq!(mode(&new.config.join(file)), 0o600, "{file} keeps its mode");
    }
    // Every row, though they were only in the WAL of an open database.
    assert_eq!(rows(&new.data.join(DATABASE)), [1, 2, 3]);
    for companion in DATABASE_COMPANIONS {
        assert!(!new.data.join(companion).exists(), "{companion} copied");
    }
    assert_eq!(
        fs::read(new.data.join("backups/list-1.json")).unwrap(),
        b"{}"
    );
    assert_eq!(
        fs::read(new.data.join("library.sqlite3.bak-1")).unwrap(),
        b"an old copy"
    );
    assert_eq!(fs::read(new.cache.join("covers/a.jpg")).unwrap(), b"jpeg");
    assert_eq!(fs::read(new.cache.join("stream/state")).unwrap(), b"engine");

    // The old config and data are all still there, with a note.
    assert!(old.config.join("settings.toml").exists());
    assert_eq!(rows(&old.data.join(DATABASE)), [1, 2, 3]);
    for folder in [&old.config, &old.data] {
        let note = fs::read_to_string(folder.join(moved_note_name())).unwrap();
        assert!(note.contains(product::NAME), "{note}");
    }
    assert!(!old.cache.exists(), "the cache was renamed, not copied");
    assert!(!staging(&new.config).exists() && !staging(&new.data).exists());
    drop(writer);
}

#[test]
fn a_second_run_does_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    folders(&old, &new, &Seams::default()).unwrap();
    // The user changes a setting under the new name.
    fs::write(new.config.join("settings.toml"), "changed").unwrap();
    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::Nothing
    );
    assert_eq!(
        fs::read(new.config.join("settings.toml")).unwrap(),
        b"changed"
    );
}

#[test]
fn a_folder_that_exists_under_the_new_name_is_never_touched() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    write(&new.config.join("settings.toml"), "fresh", 0o600);
    let outcome = folders(&old, &new, &Seams::default()).unwrap();
    assert_eq!(
        outcome,
        Outcome::Migrated(Report {
            config: Step::AlreadyThere,
            ..COPIED
        })
    );
    assert_eq!(
        fs::read(new.config.join("settings.toml")).unwrap(),
        b"fresh"
    );
    assert!(!new.config.join("feeds.toml").exists());
    assert!(!old.config.join(moved_note_name()).exists());
}

#[test]
fn without_an_old_profile_nothing_is_created() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::Nothing
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn the_same_names_do_nothing() {
    let root = tempfile::tempdir().unwrap();
    let old = dirs(root.path(), "old");
    drop(profile(&old));
    assert_eq!(
        folders(&old, &old, &Seams::default()).unwrap(),
        Outcome::Nothing
    );
    assert!(!old.config.join(moved_note_name()).exists());
}

#[test]
fn a_leftover_staging_folder_is_replaced() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    write(&staging(&new.config).join("half-written"), "junk", 0o600);
    folders(&old, &new, &Seams::default()).unwrap();
    assert!(!new.config.join("half-written").exists());
    assert!(new.config.join("settings.toml").exists());
    assert!(!staging(&new.config).exists());
}

#[test]
fn a_crash_before_the_rename_is_finished_by_the_next_run() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    let crash = Seams {
        before_commit: fail_commit,
        ..Seams::default()
    };
    let err = folders(&old, &new, &crash).unwrap_err();
    assert!(err.to_string().contains("injected"), "{err}");
    assert!(!new.config.exists(), "no half folder under the new name");
    assert!(staging(&new.config).exists());
    assert!(old.config.join("settings.toml").exists());

    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::Migrated(COPIED)
    );
    assert!(!staging(&new.config).exists());
    assert_eq!(rows(&new.data.join(DATABASE)), [1, 2, 3]);
}

#[test]
fn a_running_former_app_stops_the_start_before_any_folder_is_made() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    let held = storage::WriterLock::acquire(&old.data.join(DATABASE)).unwrap();
    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::FormerRunning
    );
    for p in [&new.config, &new.data, &new.cache] {
        assert!(!p.exists() && !staging(p).exists(), "{} made", p.display());
    }
    assert!(old.cache.exists());
    drop(held);
    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::Migrated(COPIED)
    );
}

#[test]
fn a_cache_on_another_file_system_is_left_in_place() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    let seams = Seams {
        rename_noreplace: cross_device,
        ..Seams::default()
    };
    assert_eq!(
        folders(&old, &new, &seams).unwrap(),
        Outcome::Migrated(Report {
            cache: Step::LeftInPlace,
            ..COPIED
        })
    );
    assert!(old.cache.join("covers/a.jpg").exists());
    assert!(!new.cache.exists());
    let note = fs::read_to_string(old.cache.join(moved_note_name())).unwrap();
    assert!(note.contains("empty cache"), "{note}");
    assert!(new.config.join("settings.toml").exists());
}

#[test]
fn a_rename_never_replaces_an_existing_folder() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    // A plain rename would replace the empty `b`.
    assert!(rename_noreplace(&a, &b).is_err());
    assert!(a.exists());
}

#[test]
fn the_former_app_running_is_refused_in_the_users_words() {
    match decide(Ok(Outcome::FormerRunning)) {
        Start::Refuse(why) => {
            assert!(why.contains(product::FORMER_NAME), "{why}");
            assert!(why.contains(product::NAME), "{why}");
            assert!(!why.contains("migrate-"), "a missing message: {why}");
        }
        Start::Continue => panic!("started while the former app runs"),
    }
    let failed = decide(Err(Error::Io {
        path: "/x".into(),
        source: io::Error::other("disk full"),
    }));
    assert!(
        matches!(&failed, Start::Refuse(why) if why.contains("disk full")),
        "{failed:?}"
    );
    assert_eq!(decide(Ok(Outcome::Migrated(COPIED))), Start::Continue);
    assert_eq!(decide(Ok(Outcome::Nothing)), Start::Continue);
}

#[test]
fn the_keyring_is_left_alone_without_an_old_profile() {
    let root = tempfile::tempdir().unwrap();
    let old = dirs(root.path(), "old");
    keyring(&old, || panic!("connected with no old profile"));
}

#[test]
fn the_keyring_items_follow_the_app_id() {
    use tracker::secret::fake::Fake;
    let root = tempfile::tempdir().unwrap();
    let old = dirs(root.path(), "old");
    drop(profile(&old));
    let fake = Fake::default();
    fake.insert(
        &format!("{} tracker session (faketracker)", product::FORMER_NAME),
        &[
            ("application", product::FORMER_APP_ID),
            ("tracker", "faketracker"),
        ],
        b"FICTIONAL-session-token-0001",
    );
    let store = fake.clone();
    keyring(&old, move || Ok(Box::new(store)));
    assert_eq!(fake.stored(), ["FICTIONAL-session-token-0001"]);
    assert_eq!(
        fake.attributes()[0],
        [
            ("application".to_owned(), product::APP_ID.to_owned()),
            ("tracker".to_owned(), "faketracker".to_owned())
        ]
    );
    assert_eq!(
        fake.labels(),
        [format!("{} tracker session (faketracker)", product::NAME)]
    );
}

fn own_lock_path(new: &Dirs) -> std::path::PathBuf {
    new.data.with_file_name("new.migrate")
}

#[test]
fn a_second_start_waits_for_the_first_and_finds_the_work_done() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    let held = storage::WriterLock::acquire(&own_lock_path(&new)).unwrap();
    let first = new.clone();
    let finisher = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        // The first start finishes: every folder exists under the new name.
        for p in [&first.config, &first.data, &first.cache] {
            fs::create_dir_all(p).unwrap();
        }
        drop(held);
    });
    let outcome = folders(&old, &new, &Seams::default()).unwrap();
    finisher.join().unwrap();
    assert_eq!(
        outcome,
        Outcome::Nothing,
        "nothing copied over the first start's work"
    );
    assert!(!new.config.join("settings.toml").exists());
}

#[test]
fn a_start_that_waits_too_long_is_refused_for_the_right_reason() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    let _held = storage::WriterLock::acquire(&own_lock_path(&new)).unwrap();
    let quick = Seams {
        lock_wait: std::time::Duration::from_millis(100),
        ..Seams::default()
    };
    assert_eq!(
        folders(&old, &new, &quick).unwrap(),
        Outcome::AnotherStarting
    );
    for p in [&new.config, &new.data, &new.cache] {
        assert!(!p.exists(), "{} made", p.display());
    }
    let (Start::Refuse(busy), Start::Refuse(former)) = (
        decide(Ok(Outcome::AnotherStarting)),
        decide(Ok(Outcome::FormerRunning)),
    ) else {
        panic!("started while another start migrates");
    };
    assert_ne!(busy, former);
    assert!(!busy.contains("migrate-"), "a missing message: {busy}");
}

#[test]
fn no_note_is_written_through_a_linked_folder() {
    let root = tempfile::tempdir().unwrap();
    let (old, new) = (dirs(root.path(), "old"), dirs(root.path(), "new"));
    drop(profile(&old));
    // The config folder is a link into another tree, as with dotfiles.
    let elsewhere = root.path().join("dotfiles/old-config");
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    fs::rename(&old.config, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &old.config).unwrap();
    assert_eq!(
        folders(&old, &new, &Seams::default()).unwrap(),
        Outcome::Migrated(COPIED)
    );
    assert!(new.config.join("settings.toml").exists());
    assert!(!elsewhere.join(moved_note_name()).exists());
    assert!(old.data.join(moved_note_name()).exists());
}
