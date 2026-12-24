// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Moves the data of the product's former name to the current one
//! (ADR 0036): the XDG config, data and cache folders, and the keyring
//! items.
//!
//! It runs once the app knows it is the only instance under the current
//! name, and before anything opens the settings, the library, a cache or
//! the keyring. Every step is idempotent: a folder that exists under the
//! current name is never touched, so a second start does nothing.
//!
//! **Old data is never deleted.** Config and data are small and hold
//! what cannot be rebuilt, so they are *copied*: into `<new>.migrating`
//! first (the database through SQLite's online backup, which folds in
//! the WAL), flushed, then renamed into place in one step, so a crash
//! leaves either no folder or a complete one. A note in the old folder
//! says where the data went. The cache can be gigabytes and can be
//! rebuilt, so it is *renamed*; on another file system it is left where
//! it is and the app starts with an empty cache.
//!
//! The former app may still be running under its own name: it would
//! keep writing the old library while this copy diverges. Its writer
//! lock tells, and the app refuses to start until it is closed, before
//! creating any folder (a new folder would stop the migration forever).
//!
//! Alternatives rejected: asking the user to move the folders (it loses
//! the keyring items, which only the app can rewrite), and moving config
//! and data instead of copying them (a failure halfway would leave the
//! only copy split across two folders).

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use domain::product;

/// The library database's file name in the data folder.
const DATABASE: &str = "library.sqlite3";

/// Files beside the database that the online backup replaces or that
/// belong to a running process: never copied.
const DATABASE_COMPANIONS: [&str; 3] = [
    "library.sqlite3-wal",
    "library.sqlite3-shm",
    "library.sqlite3.lock",
];

/// The three XDG folders of one product name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    /// `$XDG_CONFIG_HOME/<binary>`.
    pub config: PathBuf,
    /// `$XDG_DATA_HOME/<binary>`.
    pub data: PathBuf,
    /// `$XDG_CACHE_HOME/<binary>`.
    pub cache: PathBuf,
}

impl Dirs {
    /// The folders of the product whose executable is `binary`, `None`
    /// without a home directory.
    #[must_use]
    pub fn of(binary: &str) -> Option<Self> {
        directories::ProjectDirs::from_path(PathBuf::from(binary)).map(|d| Self {
            config: d.config_dir().to_owned(),
            data: d.data_dir().to_owned(),
            cache: d.cache_dir().to_owned(),
        })
    }

    /// Whether any of the folders exists.
    #[must_use]
    pub fn any_exists(&self) -> bool {
        [&self.config, &self.data, &self.cache]
            .into_iter()
            .any(|p| exists(p))
    }
}

/// What happened to one folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// There was no old folder.
    NothingToMove,
    /// The new folder exists: migrated already, or a fresh start.
    AlreadyThere,
    /// Copied; the old folder is kept.
    Copied,
    /// Renamed to the new place.
    Moved,
    /// Left in place: the cache is on another file system, or could not
    /// be renamed. The app starts with an empty one.
    LeftInPlace,
}

/// What [`folders`] did with each folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// The config folder.
    pub config: Step,
    /// The data folder.
    pub data: Step,
    /// The cache folder.
    pub cache: Step,
}

/// The result of [`folders`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The old and new names are the same, or nothing was left to move.
    Nothing,
    /// Some folders were moved or copied.
    Migrated(Report),
    /// The former app holds its library lock: it is running. Nothing was
    /// created; the app must not start.
    FormerRunning,
    /// Another start under the current name is migrating and did not
    /// finish within [`Seams::lock_wait`]; this one must not start.
    AnotherStarting,
}

/// Why the migration stopped. The old data is intact; the new folder
/// being built is left under `.migrating` and replaced on the next try.
#[derive(Debug)]
pub enum Error {
    /// A file system operation failed.
    Io {
        /// The path it failed on.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The database could not be copied or checked.
    Database(storage::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Database(e) => write!(f, "copying the library: {e}"),
        }
    }
}

impl std::error::Error for Error {}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_owned(),
        source,
    }
}

/// The operations a test replaces to inject failures.
#[derive(Clone, Copy)]
pub struct Seams {
    /// Renames a folder, failing if the target exists.
    pub rename_noreplace: fn(&Path, &Path) -> io::Result<()>,
    /// Runs on a complete `.migrating` folder just before it is renamed
    /// into place.
    pub before_commit: fn(&Path) -> io::Result<()>,
    /// How long to wait for another start that is migrating.
    pub lock_wait: std::time::Duration,
}

impl Default for Seams {
    fn default() -> Self {
        Self {
            rename_noreplace,
            before_commit: |_| Ok(()),
            // A copy of config and data takes well under this.
            lock_wait: std::time::Duration::from_secs(30),
        }
    }
}

/// `renameat2(RENAME_NOREPLACE)`: never replaces what is at `to`, not
/// even an empty folder, which a plain `rename` would.
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from)
}

/// Present on disk, even as a dangling link.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// `<path>.migrating`, beside it.
fn staging(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".migrating");
    path.with_file_name(name)
}

/// The note left in an old folder that was copied.
#[must_use]
pub fn moved_note_name() -> String {
    format!("MOVED-TO-{}.txt", product::NAME.to_uppercase())
}

/// Moves `old`'s folders to `new` (see the module docs).
///
/// # Errors
///
/// [`Error`] when a copy fails. The old folders are intact, the new one
/// is not created, and the next start tries again. The cache never fails
/// the migration: it is left in place instead.
pub fn folders(old: &Dirs, new: &Dirs, seams: &Seams) -> Result<Outcome, Error> {
    if old == new {
        return Ok(Outcome::Nothing);
    }
    let pending = |o: &Path, n: &Path| exists(o) && !exists(n);
    let (config, data, cache) = (
        pending(&old.config, &new.config),
        pending(&old.data, &new.data),
        pending(&old.cache, &new.cache),
    );
    if !(config || data || cache) {
        return Ok(Outcome::Nothing);
    }
    // Two starts under the current name at once: the second waits for the
    // first, then finds the work done.
    let Some(_own) = own_lock(new, seams)? else {
        return Ok(Outcome::AnotherStarting);
    };
    let (config, data, cache) = (
        pending(&old.config, &new.config),
        pending(&old.data, &new.data),
        pending(&old.cache, &new.cache),
    );
    if !(config || data || cache) {
        return Ok(Outcome::Nothing);
    }
    // Held for the whole migration: the former app cannot start meanwhile.
    let _lock = if exists(&old.data) {
        match storage::WriterLock::acquire(&old.data.join(DATABASE)) {
            Ok(lock) => Some(lock),
            Err(storage::Error::InUse { .. }) => {
                tracing::warn!(
                    "migration: {} is running; nothing moved",
                    product::FORMER_NAME
                );
                return Ok(Outcome::FormerRunning);
            }
            Err(e) => return Err(Error::Database(e)),
        }
    } else {
        None
    };
    let step = |o: &Path, n: &Path, go: bool| {
        if go {
            None
        } else if exists(n) {
            Some(Step::AlreadyThere)
        } else {
            debug_assert!(!exists(o));
            Some(Step::NothingToMove)
        }
    };
    let report = Report {
        config: match step(&old.config, &new.config, config) {
            Some(s) => s,
            None => copy_folder(&old.config, &new.config, false, seams)?,
        },
        data: match step(&old.data, &new.data, data) {
            Some(s) => s,
            None => copy_folder(&old.data, &new.data, true, seams)?,
        },
        cache: step(&old.cache, &new.cache, cache).unwrap_or_else(|| move_cache(old, new, seams)),
    };
    for (what, s) in [
        ("config", report.config),
        ("data", report.data),
        ("cache", report.cache),
    ] {
        tracing::info!("migration: {what} folder: {s:?}");
    }
    Ok(Outcome::Migrated(report))
}

/// The migration's own lock under the current name, beside the new data
/// folder (`<data>.migrate.lock`): never inside it, as the folder must not
/// exist before its copy does. Waits up to [`Seams::lock_wait`] for
/// another start that holds it; `None` if it is still held then.
fn own_lock(new: &Dirs, seams: &Seams) -> Result<Option<storage::WriterLock>, Error> {
    let mut name = new.data.file_name().unwrap_or_default().to_owned();
    name.push(".migrate");
    let path = new.data.with_file_name(name);
    let deadline = std::time::Instant::now() + seams.lock_wait;
    loop {
        match storage::WriterLock::acquire(&path) {
            Ok(lock) => return Ok(Some(lock)),
            Err(storage::Error::InUse { .. }) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(storage::Error::InUse { .. }) => {
                tracing::warn!("migration: another start is still moving the data");
                return Ok(None);
            }
            Err(e) => return Err(Error::Database(e)),
        }
    }
}

/// Copies `old` to `new` through `<new>.migrating`.
fn copy_folder(old: &Path, new: &Path, data: bool, seams: &Seams) -> Result<Step, Error> {
    let stage = staging(new);
    if exists(&stage) {
        // Left by a run that stopped before the rename: ours, never the
        // user's, and incomplete.
        tracing::info!("migration: replacing the unfinished {}", stage.display());
        fs::remove_dir_all(&stage).map_err(io_at(&stage))?;
    }
    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent).map_err(io_at(parent))?;
    }
    copy_tree(old, &stage, data)?;
    (seams.before_commit)(&stage).map_err(io_at(&stage))?;
    (seams.rename_noreplace)(&stage, new).map_err(io_at(new))?;
    if let Some(parent) = new.parent() {
        sync_dir(parent)?;
    }
    leave_note(old, &copied_note(new));
    Ok(Step::Copied)
}

/// Copies the folder `from` to the new folder `to`, keeping modes. In
/// the data folder, the database goes through the online backup and its
/// companions are skipped.
fn copy_tree(from: &Path, to: &Path, data: bool) -> Result<(), Error> {
    let mode = fs::metadata(from)
        .map_err(io_at(from))?
        .permissions()
        .mode();
    fs::DirBuilder::new()
        .mode(mode & 0o7777)
        .create(to)
        .map_err(io_at(to))?;
    for entry in fs::read_dir(from).map_err(io_at(from))? {
        let entry = entry.map_err(io_at(from))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(io_at(&src))?;
        let name = entry.file_name();
        if kind.is_dir() {
            copy_tree(&src, &dst, false)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&src).map_err(io_at(&src))?;
            std::os::unix::fs::symlink(target, &dst).map_err(io_at(&dst))?;
        } else if !kind.is_file() {
            tracing::info!("migration: skipping {}, not a file", src.display());
        } else if data && name == DATABASE {
            storage::copy_database(&src, &dst).map_err(Error::Database)?;
        } else if data && DATABASE_COMPANIONS.iter().any(|c| name == *c) {
            // Folded into the copy by the backup, or a live process's.
        } else {
            fs::copy(&src, &dst).map_err(io_at(&dst))?;
            fs::File::open(&dst)
                .and_then(|f| f.sync_all())
                .map_err(io_at(&dst))?;
        }
    }
    sync_dir(to)
}

fn sync_dir(dir: &Path) -> Result<(), Error> {
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(io_at(dir))
}

/// Writes the note that says where the data went. A failure is logged:
/// the copy is complete either way.
fn leave_note(old: &Path, text: &str) {
    // Through a link, the note would land in a folder the user may share
    // with something else, or keep in a dotfiles repository.
    if fs::symlink_metadata(old).is_ok_and(|m| m.file_type().is_symlink()) {
        tracing::info!("migration: no note in {}, a link", old.display());
        return;
    }
    let note = old.join(moved_note_name());
    if exists(&note) {
        return;
    }
    if let Err(e) = fs::write(&note, text) {
        tracing::warn!("migration: cannot write {}: {e}", note.display());
    }
}

/// The note in a folder that was copied to `new`.
fn copied_note(new: &Path) -> String {
    format!(
        "{former} is now called {name}.\n\
         On {when} this folder was copied to:\n{path}\n\
         {name} no longer reads this folder. Nothing here was changed or deleted; \
         you can remove it once {name} shows your data.\n",
        former = product::FORMER_NAME,
        name = product::NAME,
        when = jiff::Timestamp::now(),
        path = new.display(),
    )
}

/// The note in a cache folder that stayed where it was.
fn cache_note(new: &Path) -> String {
    format!(
        "{former} is now called {name}.\n\
         This cache is on another file system than {path}, so it was not moved, \
         and {name} starts with an empty cache there. Nothing in it is needed: \
         you can remove this folder.\n",
        former = product::FORMER_NAME,
        name = product::NAME,
        path = new.display(),
    )
}

/// Renames the cache folder; leaves it in place if it cannot.
fn move_cache(old: &Dirs, new: &Dirs, seams: &Seams) -> Step {
    if let Some(parent) = new.cache.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        tracing::warn!("migration: cache left in place: {}: {e}", parent.display());
        return Step::LeftInPlace;
    }
    match (seams.rename_noreplace)(&old.cache, &new.cache) {
        Ok(()) => Step::Moved,
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {
            tracing::warn!(
                "migration: the cache is on another file system; left in place, \
                 starting with an empty one"
            );
            leave_note(&old.cache, &cache_note(&new.cache));
            Step::LeftInPlace
        }
        Err(e) => {
            tracing::warn!("migration: cache left in place: {e}");
            Step::LeftInPlace
        }
    }
}

/// Moves the keyring items of the former app id to the current one, if
/// the old folders show the former app was used. Runs on every start
/// until it is done: a locked or missing store is retried next time.
pub fn keyring(
    old: &Dirs,
    connect: impl FnOnce() -> Result<Box<dyn tracker::secret::Backend>, tracker::secret::Unavailable>,
) {
    if product::FORMER_APP_ID == product::APP_ID || !old.any_exists() {
        return;
    }
    let backend = match connect() {
        Ok(b) => b,
        Err(why) => {
            tracing::info!("migration: keyring not moved yet: {why}");
            return;
        }
    };
    match tracker::secret::migrate_app_id(
        backend.as_ref(),
        (product::FORMER_APP_ID, product::FORMER_NAME),
        (product::APP_ID, product::NAME),
    ) {
        Ok(done) if done == tracker::secret::Migrated::default() => {}
        Ok(done) => tracing::info!(
            "migration: keyring items moved: {}, kept for a retry: {}",
            done.moved,
            done.kept
        ),
        Err(why) => tracing::info!("migration: keyring not moved yet: {why}"),
    }
}

/// What the start should do after [`at_start`].
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    /// Go on.
    Continue,
    /// Stop: the message says why, for the terminal and the log.
    Refuse(String),
}

/// The whole migration at start, with the real folders and keyring.
#[must_use]
pub fn at_start() -> Start {
    let (Some(old), Some(new)) = (Dirs::of(product::FORMER_BINARY), Dirs::of(product::BINARY))
    else {
        return Start::Continue;
    };
    let start = decide(folders(&old, &new, &Seams::default()));
    if start == Start::Continue {
        keyring(&old, tracker::secret::connect);
    }
    start
}

/// Turns the folder migration's result into the start's decision, with
/// the message in the user's language.
fn decide(result: Result<Outcome, Error>) -> Start {
    let i18n = crate::i18n::I18n::new(crate::i18n::negotiate(None, &|k| std::env::var(k).ok()));
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("former", product::FORMER_NAME);
    match result {
        Ok(Outcome::Nothing | Outcome::Migrated(_)) => Start::Continue,
        Ok(Outcome::AnotherStarting) => {
            Start::Refuse(i18n.message("migrate-another-start", Some(&args)))
        }
        Ok(Outcome::FormerRunning) => {
            Start::Refuse(i18n.message("migrate-former-running", Some(&args)))
        }
        Err(e) => {
            tracing::error!("migration: {e}");
            args.set("error", e.to_string());
            Start::Refuse(i18n.message("migrate-failed", Some(&args)))
        }
    }
}

#[cfg(test)]
mod tests;
