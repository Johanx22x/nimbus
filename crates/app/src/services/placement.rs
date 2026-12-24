// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Placement: a complete download's readable files put into the
//! downloads library folder, that folder scanned, and the work linked to
//! the tracker entry it was downloaded for (ADR 0020; M2 plan, "Library
//! entry" and flow F6).
//!
//! The downloads folder may hold the user's own files, so placement
//! only ever creates, and removal only ever deletes, what the database
//! records as Nimbus's:
//!
//! - **Checked first.** A `.cbz`, `.zip`, `.epub` or `.pdf` is opened with
//!   the reader's [`BookLimits`] (its directory or page tree read and its
//!   pages counted, nothing extracted); images are grouped by their folder in the
//!   torrent, and each is held to [`BookLimits::max_entry_size`] and, by
//!   its header, to [`ImageLimits`]. Anything else, or anything that
//!   fails, is marked unreadable and stays in the engine's copy only,
//!   which goes when seeding ends.
//! - **RAR, 7z and tar** (`.cbr`, `.rar`, `.cb7`, `.7z`, `.cbt`, `.tar`)
//!   are told by their bytes: one that is really a ZIP is placed as the
//!   `.cbz` (or `.epub`) it is; a real one is repacked as a `.cbz` by
//!   [`super::repack`], outside the app process (ADR 0028), written to
//!   the temporary file and checked with the reader like any book. The
//!   engine's copy stays as it is, for seeding. Without `bsdtar` such a
//!   file waits, and the download says why, until a retry finds it.
//!   A repacked file has a size of its own, so its record is checked by
//!   its time and content only, and a copy a crash left is recognised by
//!   repacking the engine's file again, which gives the same bytes.
//! - **Our names.** The work folder is named after the work's title in
//!   the user's title language, as the download recorded it when it was
//!   started; a book after the work and the numbers our parser reads
//!   (`names`). Nothing the torrent names becomes a path unless it is
//!   cleaned first, and then only as the tail of one of our names.
//! - **Never over anything, never shared with the engine.** The file is
//!   a copy of the engine's, which keeps seeding and is never moved: a
//!   temporary file created new, filled with a clone of the engine's
//!   blocks (`FICLONE`, no second copy on disk where the file system
//!   shares blocks) or else with a copy of its bytes, synced, then
//!   renamed without replacing (`RENAME_NOREPLACE`), and the folder
//!   synced. Never a hard link: librqbit opens each file of a torrent
//!   read and write on every start, sets its length and writes again any
//!   piece that fails its hash, so through a shared inode the engine
//!   would change the library's file, and its time. A name that is taken,
//!   on disk or by any download's record, gets ` (2)`, ` (3)` and so on.
//!   A work folder that is there is used as it is; one placement creates
//!   is recorded right after.
//! - **Intent first.** Each file's path is recorded before the file is
//!   made, and confirmed after. A crash in between is settled on the
//!   next run, before anything else ([`Placement::place`]): a file at
//!   the intended path that is the engine's copy (same size and
//!   content) is confirmed; anything else is left alone, as the
//!   user's, and the intent dropped.
//! - **Again is harmless.** Placement runs once per completion and once
//!   per start while the download is placing; a placed file is never
//!   placed again, and the work folder, the scan and the link come out
//!   the same.
//! - **Removal with the library copy** ([`LibraryCopy::delete`])
//!   deletes only recorded files that are still what was placed (size,
//!   modification time and content hash), and then the folders placement
//!   created, if they are empty. Every folder on the way is opened
//!   without following a link, and a file is unlinked only if its name
//!   still holds the file that was checked.
//!
//! - **Anime** goes to the anime folder by the same rules (M3 plan,
//!   scope 13; `anime`): only videos whose first bytes are Matroska,
//!   `WebM` or MP4 ([`domain::media::sniff`]), named by the work and our
//!   numbers (`<work>/Season 02/<work> - S02E05.mkv`, extras in
//!   `Specials/`); the subtitles and audio paired with a placed video,
//!   checked by their size and first bytes, under its stem with their
//!   language (`… - S02E05.es-419.ass`); fonts only in the work's
//!   `Fonts/` folder. The whole-file hash is computed while copying. A
//!   cached episode kept (ADR 0026) is placed the same way once it is a
//!   download, and the playback of each video moves to its chapter when
//!   the work is recorded (`Store::download_set_work`).
//!
//! Every call blocks on the disk and the database: run them off the UI
//! thread. [`Hooks::files_complete`] starts a thread of its own.

mod anime;
mod names;
#[cfg(test)]
mod tests;

/// Entry points for the fuzz targets (`fuzz/`), built only under
/// `cargo fuzz`, which sets `--cfg fuzzing`. Not an API.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    pub use super::names::{
        EpisodeNumbers, FONTS, MAX_EPISODE_STEM_BYTES, MAX_FOLDER_BYTES, MAX_LABEL_BYTES,
        MAX_STEM_BYTES, MAX_SUFFIX, SPECIALS, attempt, book_stem, clean, companion, episode, font,
        work_folder,
    };
}

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, Write};
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, Weak};
use std::time::SystemTime;

use domain::download::{
    Download, DownloadFile, DownloadPurpose, DownloadState, FileStatus, PlacedFile,
};
use domain::ids::{DownloadId, WorkId};
use domain::library::{ContentHash, MediaKind};
use domain::time::Timestamp;
use domain::tracker::TrackerLink;
use reader::{BookLimits, ImageLimits};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use storage::Store;
use torrent::FREE_SPACE_MARGIN;

use super::downloads::{DownloadService, FailureReason, Hooks, LibraryCopy};
use super::repack::{self, Format, RepackError, Repacker};
use super::worker;

/// Book extensions placed as files, in lowercase.
const BOOKS: &[&str] = &["cbz", "zip", "epub", "pdf"];
/// Image extensions placed as pages of a folder, in lowercase: the
/// scanner's list, less what the image checks cannot read.
const IMAGES: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// The free space on a disk, and whether to clone blocks. The real
/// one is [`SystemDisk`]; tests give their own.
pub trait Disk: Send + Sync {
    /// Bytes free for us on the file system of `folder`.
    ///
    /// # Errors
    ///
    /// What reading it failed with.
    fn free_bytes(&self, folder: &Path) -> io::Result<u64>;

    /// Whether to try a clone of the engine's blocks (`FICLONE`) before
    /// copying its bytes.
    fn clones(&self) -> bool {
        true
    }
}

/// The file system as it is.
pub struct SystemDisk;

impl Disk for SystemDisk {
    fn free_bytes(&self, folder: &Path) -> io::Result<u64> {
        let stat = rustix::fs::statvfs(folder)?;
        Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
}

/// Gives the repacker for RAR, 7z and tar archives, when there is one
/// ([`Repacker::system`] in the app). Asked each time one is needed, so
/// a `bsdtar` installed meanwhile is found on a retry.
pub type Repackers = Arc<dyn Fn() -> Option<Arc<Repacker>> + Send + Sync>;

/// Runs after placement changed what the downloads folder holds and
/// merged it: the UI reads the library again, and sync links and syncs.
pub type Scanned = Arc<dyn Fn() + Send + Sync>;

/// What [`Placement::new`] needs.
pub struct PlacementSetup {
    /// The library database.
    pub store: Store,
    /// The managed folder manga goes to (`library.downloads_folder`).
    pub downloads_folder: PathBuf,
    /// The engine root, one folder per info hash inside.
    pub engine_root: PathBuf,
    /// The managed folder anime goes to
    /// (`library.anime_downloads_folder`) and its engine root, if anime
    /// has a folder.
    pub anime: Option<AnimeFolders>,
    /// Free space and block clones.
    pub disk: Arc<dyn Disk>,
    /// See [`Scanned`].
    pub scanned: Scanned,
    /// See [`Repackers`].
    pub repackers: Repackers,
}

/// The anime folder and the engine root inside it.
#[derive(Debug, Clone)]
pub struct AnimeFolders {
    /// The managed folder (`~/Anime` by default).
    pub downloads: PathBuf,
    /// The engine's anime root, `.engine` inside it.
    pub engine_root: PathBuf,
}

/// Why placement did not finish.
#[derive(Debug)]
pub enum PlaceError {
    /// The download is not placing any more: removed, finished or gone.
    Gone,
    /// The downloads folder is not there, as when its disk is away.
    FolderUnavailable,
    /// A kind of media with no managed folder: anime without a home
    /// directory or a setting.
    Unsupported,
    /// The disk lacks room for the files plus [`FREE_SPACE_MARGIN`].
    NoSpace {
        /// Bytes the files to place need.
        needed: u64,
        /// Bytes free when it was checked.
        available: u64,
    },
    /// The disk failed: what was being done, and how.
    Io(&'static str, io::ErrorKind),
    /// The scan of the downloads folder failed (text for the log).
    Scan(String),
    /// Some files are RAR, 7z or tar archives, and there is no `bsdtar`
    /// to repack them; the rest is placed.
    NeedsRepacker,
    /// The database failed.
    Store(storage::Error),
}

impl std::fmt::Display for PlaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gone => f.write_str("the download is not being placed"),
            Self::FolderUnavailable => f.write_str("the downloads folder is not there"),
            Self::Unsupported => f.write_str("no managed folder for this kind of media"),
            Self::NoSpace { needed, available } => write!(
                f,
                "not enough free space to place: {needed} bytes needed, {available} free"
            ),
            Self::Io(what, kind) => write!(f, "cannot {what}: {kind}"),
            Self::Scan(e) => write!(f, "cannot scan the downloads folder: {e}"),
            Self::NeedsRepacker => f.write_str("some files need bsdtar to be placed"),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PlaceError {}

impl From<storage::Error> for PlaceError {
    fn from(e: storage::Error) -> Self {
        match e {
            storage::Error::NotFound {
                what: "download", ..
            } => Self::Gone,
            other => Self::Store(other),
        }
    }
}

fn io_error(what: &'static str) -> impl Fn(io::Error) -> PlaceError {
    move |e| PlaceError::Io(what, e.kind())
}

fn errno(what: &'static str) -> impl Fn(Errno) -> PlaceError {
    move |e| PlaceError::Io(what, io::Error::from(e).kind())
}

/// What became of the work after placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// It was linked to the download's tracker entry now.
    Linked,
    /// It was already linked to that entry.
    AlreadyLinked,
    /// It is linked to another entry of that tracker: left as it is, for
    /// the user to settle.
    Conflict,
    /// The download was picked for no tracker entry.
    NoTarget,
    /// No work was found, as when nothing was readable.
    NoWork,
}

/// What a finished placement did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// Files of the download in the library, from this run or before.
    pub placed: usize,
    /// Selected files that cannot be read, left in the engine's copy.
    pub unreadable: usize,
    /// The work they make up, after the scan.
    pub work: Option<WorkId>,
    /// The work's link to the tracker entry.
    pub link: Link,
}

/// The downloads folder and the engine root, for manga and anime.
#[derive(Debug, Clone)]
struct Folders {
    downloads: PathBuf,
    engine_root: PathBuf,
    anime: Option<AnimeFolders>,
}

/// Placement. Share it behind an [`Arc`]; give it to the download
/// service as its [`Hooks`] and [`LibraryCopy`], then
/// [`Placement::attach`] the service.
pub struct Placement {
    store: Store,
    /// The downloads folder as set now, and the engine root in it; a
    /// download keeps the folder it was first placed into
    /// ([`Download::library_root`]). Moved with the service's root
    /// ([`Hooks::root_moved`]).
    folders: RwLock<Folders>,
    disk: Arc<dyn Disk>,
    scanned: Scanned,
    repackers: Repackers,
    /// One placement or removal at a time.
    busy: Mutex<()>,
    service: OnceLock<Weak<DownloadService>>,
    me: Weak<Self>,
}

impl Placement {
    /// Placement as `setup` says, with no service attached.
    #[must_use]
    pub fn new(setup: PlacementSetup) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            store: setup.store,
            folders: RwLock::new(Folders {
                downloads: setup.downloads_folder,
                engine_root: setup.engine_root,
                anime: setup.anime,
            }),
            disk: setup.disk,
            scanned: setup.scanned,
            repackers: setup.repackers,
            busy: Mutex::new(()),
            service: OnceLock::new(),
            me: me.clone(),
        })
    }

    /// The service whose downloads move on once placed. Only the first
    /// call counts.
    pub fn attach(&self, service: &Arc<DownloadService>) {
        let _ = self.service.set(Arc::downgrade(service));
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn folders(&self) -> Folders {
        self.folders
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The downloads folder new placements go to.
    #[must_use]
    pub fn downloads_folder(&self) -> PathBuf {
        self.folders().downloads
    }

    /// The managed folder new placements of `kind` go to, and its engine
    /// root; `None` for anime without a folder.
    fn roots(&self, kind: MediaKind) -> Option<(PathBuf, PathBuf)> {
        let folders = self.folders();
        match kind {
            MediaKind::Manga => Some((folders.downloads, folders.engine_root)),
            MediaKind::Anime => folders.anime.map(|a| (a.downloads, a.engine_root)),
        }
    }

    /// Places download `id` and tells the service how it went: placed,
    /// it moves on; otherwise it waits in placing, and says why.
    pub fn run(&self, id: DownloadId) {
        let result = self.place(id);
        let Some(service) = self.service.get().and_then(Weak::upgrade) else {
            return;
        };
        let held = match result {
            Ok(placed) => {
                tracing::info!(
                    "placed {id}: {} files, {} unreadable",
                    placed.placed,
                    placed.unreadable
                );
                if let Err(e) = service.placed(id) {
                    tracing::warn!("cannot record {id} as placed: {e}");
                }
                if placed.link == Link::Conflict {
                    service.note_conflict(id);
                }
                return;
            }
            Err(PlaceError::Gone) => return,
            Err(PlaceError::NoSpace { .. }) => FailureReason::NoSpaceToPlace,
            Err(PlaceError::FolderUnavailable) => FailureReason::FolderUnavailable,
            Err(PlaceError::NeedsRepacker) => FailureReason::NeedsRepacker,
            Err(e) => {
                tracing::warn!("cannot place {id}: {e}");
                FailureReason::NotPlaced
            }
        };
        service.hold(id, held);
    }

    /// Places download `id`, which must be placing: see the [module
    /// documentation](self). Safe to call again, after a crash included.
    ///
    /// # Errors
    ///
    /// [`PlaceError`]; what was placed before the error stays recorded.
    pub fn place(&self, id: DownloadId) -> Result<Placed, PlaceError> {
        let _busy = self.lock();
        let download = self.store.download(id)?.ok_or(PlaceError::Gone)?;
        // A cached episode is never placed: the cache keeps it until it
        // is kept (ADR 0026).
        if download.state != DownloadState::Placing || download.purpose == DownloadPurpose::Cache {
            return Err(PlaceError::Gone);
        }
        let (folder, engine_root) = self.roots(download.kind).ok_or(PlaceError::Unsupported)?;
        // The folder it was first placed into, if it was: the setting may
        // have changed since only once every download was done, so this
        // is the one for a download that is still placing.
        let root_path = download.library_root.clone().unwrap_or(folder);
        if !root_path.is_dir() {
            return Err(PlaceError::FolderUnavailable);
        }
        let root_path = self.store.download_set_library_root(id, &root_path)?;
        let root_path = root_path.as_path();
        let root = open_dir(root_path).map_err(io_error("open the downloads folder"))?;
        let engine = engine_root.join(download.info_hash.to_string());
        self.reconcile(root_path, &download, &engine)?;
        let files = self.store.download_files(id)?;
        let pending: Vec<&DownloadFile> = files
            .iter()
            .filter(|f| f.status == FileStatus::Pending)
            .collect();
        let mut work_name = earlier_folder(&files);
        let mut waiting = false;
        if !pending.is_empty() {
            let needed: u64 = pending.iter().map(|f| f.size).sum();
            let available = self
                .disk
                .free_bytes(root_path)
                .map_err(io_error("read the free space"))?;
            if needed.saturating_add(FREE_SPACE_MARGIN) > available {
                return Err(PlaceError::NoSpace { needed, available });
            }
            let (name, work) = self.work_dir(root_path, &root, &download, &files)?;
            let job = Job {
                root: root_path,
                download: &download,
                engine: &engine,
                work: &work,
                work_name: &name,
            };
            if download.kind == MediaKind::Anime {
                self.place_anime(&job, &files)?;
            } else {
                waiting = self.place_books(&job, &pending)?;
                self.place_images(&job, &files)?;
                for f in &pending {
                    if extension(&f.rel_path).is_none_or(|e| {
                        !BOOKS.contains(&e.as_str())
                            && !IMAGES.contains(&e.as_str())
                            && !repack::repackable_extension(&e)
                    }) {
                        self.mark_unreadable(id, f.index)?;
                    }
                }
            }
            work_name = Some(name);
        }
        let placed = self.finish(root_path, &download, work_name.as_deref())?;
        if waiting {
            return Err(PlaceError::NeedsRepacker);
        }
        Ok(placed)
    }

    /// Scans the downloads folder and links the work.
    fn finish(
        &self,
        root: &Path,
        download: &Download,
        work_name: Option<&str>,
    ) -> Result<Placed, PlaceError> {
        let id = download.id;
        worker::scan_folder(&self.store, root).map_err(PlaceError::Scan)?;
        let files = self.store.download_files(id)?;
        let count = |status| files.iter().filter(|f| f.status == status).count();
        let (placed, unreadable) = (count(FileStatus::Placed), count(FileStatus::Unreadable));
        let work = match work_name {
            Some(name) if placed > 0 => self.work_at(root, Path::new(name))?,
            _ => None,
        };
        let link = match (work, &download.target) {
            (None, _) => Link::NoWork,
            (Some(work), target) => {
                self.store
                    .download_set_work(id, work)
                    .map_err(|e| match e {
                        storage::Error::Invalid(_) => PlaceError::Gone,
                        other => other.into(),
                    })?;
                match target {
                    None => Link::NoTarget,
                    Some(target) => match self.store.link(work, &target.tracker)? {
                        None => {
                            self.store.set_link(TrackerLink {
                                work,
                                tracker: target.tracker.clone(),
                                remote_id: target.remote_id.clone(),
                                status: None,
                                score: None,
                                remote_progress: None,
                                synced_at: None,
                            })?;
                            Link::Linked
                        }
                        Some(l) if l.remote_id == target.remote_id => Link::AlreadyLinked,
                        Some(_) => Link::Conflict,
                    },
                }
            }
        };
        (self.scanned)();
        Ok(Placed {
            placed,
            unreadable,
            work,
            link,
        })
    }

    /// The work stored at `path` in the downloads folder, after a scan.
    fn work_at(&self, root: &Path, path: &Path) -> Result<Option<WorkId>, PlaceError> {
        let stored = worker::stored_folder(&self.store, root);
        let Some(folder) = self.store.folders()?.into_iter().find(|f| f.path == stored) else {
            return Ok(None);
        };
        Ok(self
            .store
            .works(Some(folder.id))?
            .into_iter()
            .find(|w| w.path == path)
            .map(|w| w.id))
    }

    /// Settles the intents a crash left: each is confirmed when the file
    /// there is the engine's copy, and dropped otherwise.
    fn reconcile(&self, root: &Path, download: &Download, engine: &Path) -> Result<(), PlaceError> {
        let id = download.id;
        for f in self.store.download_files(id)? {
            let (FileStatus::Pending, Some(intent)) = (f.status, &f.intent) else {
                continue;
            };
            let target = root.join(intent);
            remove_part(root, intent, id, f.index);
            // Told only once a file is there: a repacked one is repacked
            // again, which a crash during the first repack makes pointless.
            let expected = || self.expected(download.kind, &engine.join(&f.rel_path), &f, intent);
            match ours(expected, &target).map_err(io_error("check a placed file"))? {
                Some(hash) => {
                    let modified = modified(&target).map_err(io_error("read a placed file"))?;
                    self.store.download_mark_file(
                        id,
                        f.index,
                        domain::download::Placement::Placed(PlacedFile {
                            path: intent.clone(),
                            modified,
                            hash,
                        }),
                    )?;
                }
                None => {
                    self.store.download_drop_intent(id, f.index)?;
                }
            }
        }
        Ok(())
    }

    /// The work folder, opened, and its name: the one an earlier run
    /// used, the local work's own folder here, or one named after the
    /// work's title; created if missing.
    fn work_dir(
        &self,
        root_path: &Path,
        root: &OwnedFd,
        download: &Download,
        files: &[DownloadFile],
    ) -> Result<(String, OwnedFd), PlaceError> {
        let base = match earlier_folder(files) {
            Some(name) => name,
            None => self.existing_work(root_path, download)?.unwrap_or_else(|| {
                download
                    .work_title
                    .as_deref()
                    .and_then(names::work_folder)
                    .or_else(|| self.local_title(download))
                    .unwrap_or_else(|| names::fallback_folder(download.id.raw()))
            }),
        };
        for n in 1..=names::MAX_SUFFIX {
            let name = names::attempt(&base, n, "");
            if let Some(fd) =
                self.dir_at(download.kind, root_path, root, &name, Path::new(&name))?
            {
                return Ok((name, fd));
            }
        }
        Err(PlaceError::Io(
            "find a free folder name",
            io::ErrorKind::AlreadyExists,
        ))
    }

    /// The folder `name` in `parent` (at `rel` from the downloads
    /// folder), opened without following a link, and created (and
    /// recorded) if missing. `None` when something else has that name.
    fn dir_at(
        &self,
        kind: MediaKind,
        root: &Path,
        parent: &OwnedFd,
        name: &str,
        rel: &Path,
    ) -> Result<Option<OwnedFd>, PlaceError> {
        match rustix::fs::mkdirat(parent, name, Mode::from_raw_mode(0o755)) {
            Ok(()) => {
                // Recorded right after: a crash in between leaves at worst
                // an empty folder Nimbus will not remove.
                self.store.download_folder_created(kind, root, rel, now())?;
                rustix::fs::fsync(parent).map_err(errno("sync the downloads folder"))?;
            }
            Err(Errno::EXIST) => {}
            Err(e) => return Err(errno("create a work folder")(e)),
        }
        match open_dir_at(parent, name) {
            Ok(fd) => Ok(Some(fd)),
            Err(Errno::NOTDIR | Errno::LOOP) => Ok(None),
            Err(e) => Err(errno("open a work folder")(e)),
        }
    }

    /// A local work's folder in the downloads folder to place into: the
    /// download's own local work, or one linked to its tracker entry.
    fn existing_work(
        &self,
        root: &Path,
        download: &Download,
    ) -> Result<Option<String>, PlaceError> {
        let stored = worker::stored_folder(&self.store, root);
        let Some(folder) = self.store.folders()?.into_iter().find(|f| f.path == stored) else {
            return Ok(None);
        };
        let mut candidates: Vec<WorkId> = download.work.into_iter().collect();
        if let Some(target) = &download.target {
            candidates.extend(
                self.store
                    .works_linked_to(&target.tracker, &target.remote_id)?,
            );
        }
        for id in candidates {
            let Some(work) = self.store.work(id)? else {
                continue;
            };
            let mut parts = work.path.components();
            let (Some(Component::Normal(name)), None) = (parts.next(), parts.next()) else {
                continue;
            };
            let Some(name) = name.to_str() else {
                continue;
            };
            let is_dir = std::fs::symlink_metadata(root.join(name)).is_ok_and(|m| m.is_dir());
            if work.folder == folder.id && is_dir {
                return Ok(Some(name.to_owned()));
            }
        }
        Ok(None)
    }

    /// The local work's title, cleaned, when the download has one.
    fn local_title(&self, download: &Download) -> Option<String> {
        let work = self.store.work(download.work?).ok()??;
        names::work_folder(&work.title)
    }

    fn mark_unreadable(&self, id: DownloadId, index: u32) -> Result<(), PlaceError> {
        self.store
            .download_mark_file(id, index, domain::download::Placement::Unreadable)
            .map_err(|e| match e {
                storage::Error::Invalid(_) => PlaceError::Gone,
                other => other.into(),
            })
    }

    /// Places the pending books, each checked with the reader first; RAR,
    /// 7z and tar archives by what they hold. Whether any waits for a
    /// repacker.
    fn place_books(&self, job: &Job<'_>, pending: &[&DownloadFile]) -> Result<bool, PlaceError> {
        let mut waiting = false;
        for f in pending {
            let Some(ext) = extension(&f.rel_path) else {
                continue;
            };
            let source = job.engine.join(&f.rel_path);
            let original = file_name(&f.rel_path);
            let stem = names::book_stem(job.work_name, &original);
            let dir_rel = Path::new(job.work_name);
            if BOOKS.contains(&ext.as_str()) {
                if !book_readable(&source) {
                    self.mark_unreadable(job.download.id, f.index)?;
                    continue;
                }
                self.place_file(job, f, job.work, dir_rel, &stem, &ext)?;
                continue;
            }
            if !repack::repackable_extension(&ext) {
                continue;
            }
            match repack::sniff(&source) {
                // A ZIP under another name: placed as the ZIP it is.
                Ok(Format::Zip) => {
                    if !book_readable(&source) {
                        self.mark_unreadable(job.download.id, f.index)?;
                        continue;
                    }
                    let ext = if is_epub(&source) { "epub" } else { "cbz" };
                    self.place_file(job, f, job.work, dir_rel, &stem, ext)?;
                }
                Ok(format) if format.repacked() => match (self.repackers)() {
                    Some(repacker) => self.place_repacked(job, f, &repacker, &stem)?,
                    None => waiting = true,
                },
                _ => self.mark_unreadable(job.download.id, f.index)?,
            }
        }
        Ok(waiting)
    }

    /// Repacks file `f` as `<stem>.cbz` in the work folder, or the first
    /// free ` (n)` after it: the intent recorded, the CBZ written to a
    /// temporary file and checked with the reader, renamed without
    /// replacing, the placement recorded. One that cannot be repacked is
    /// marked unreadable.
    fn place_repacked(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        repacker: &Repacker,
        stem: &str,
    ) -> Result<(), PlaceError> {
        let id = job.download.id;
        let source = job.engine.join(&f.rel_path);
        let dir_rel = Path::new(job.work_name);
        let part = part_name(id, f.index);
        // Asked on every entry, the store at most every tenth of a
        // second: removing the download stops the run.
        let cancel = repack::throttled(repack::CANCEL_INTERVAL, || self.gone(id).unwrap_or(false));
        for n in 1..=names::MAX_SUFFIX {
            let name = names::attempt(stem, n, "cbz");
            if exists_at(job.work, &name) {
                continue;
            }
            let rel = dir_rel.join(&name);
            match self.store.download_intend_placement(id, f.index, &rel) {
                Ok(()) => {}
                Err(storage::Error::Invalid(_)) => {
                    if self.gone(id)? {
                        return Err(PlaceError::Gone);
                    }
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
            let part_path = job.root.join(dir_rel).join(&part);
            let filled = put_with(job.work, &name, &part, |out| {
                match repacker.repack(&source, &mut *out, &cancel) {
                    Ok(done) => {
                        out.sync_all()
                            .map_err(|e| PlaceError::Io("write a repacked book", e.kind()))?;
                        if book_readable(&part_path) {
                            Ok(Some(done.hash))
                        } else {
                            Ok(None)
                        }
                    }
                    Err(RepackError::Write(kind)) => {
                        Err(PlaceError::Io("write a repacked book", kind))
                    }
                    Err(RepackError::Cancelled) => Err(PlaceError::Gone),
                    Err(e) => {
                        tracing::info!("a downloaded archive cannot be repacked: {e}");
                        Ok(None)
                    }
                }
            });
            let hash = match filled {
                Ok(Filled::Placed(hash)) => hash,
                Ok(Filled::Taken) => continue,
                Ok(Filled::Refused) => {
                    self.store.download_drop_intent(id, f.index)?;
                    return self.mark_unreadable(id, f.index);
                }
                Err(PlaceError::Gone) if !self.gone(id)? => {
                    // The app is quitting: the intent stays for the next
                    // run, which removes the temporary file first.
                    return Err(PlaceError::Io(
                        "repack a downloaded archive",
                        io::ErrorKind::Interrupted,
                    ));
                }
                Err(e) => return Err(e),
            };
            return self.record_placed(job, f, job.work, &name, rel, hash);
        }
        Err(PlaceError::Io(
            "find a free file name",
            io::ErrorKind::AlreadyExists,
        ))
    }

    /// Records file `f` as placed at `rel` (named `name` in `dir`); a
    /// download removed meanwhile loses the file made just now.
    fn record_placed(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        dir: &OwnedFd,
        name: &str,
        rel: PathBuf,
        hash: ContentHash,
    ) -> Result<(), PlaceError> {
        let id = job.download.id;
        let modified = modified(&job.root.join(&rel)).map_err(io_error("read a placed file"))?;
        let recorded = self.store.download_mark_file(
            id,
            f.index,
            domain::download::Placement::Placed(PlacedFile {
                path: rel,
                modified,
                hash,
            }),
        );
        match recorded {
            Ok(()) => Ok(()),
            Err(e) => {
                // Removed meanwhile: the file is ours, made just now.
                let _ = rustix::fs::unlinkat(dir, name, AtFlags::empty());
                if self.gone(id)? {
                    Err(PlaceError::Gone)
                } else {
                    Err(e.into())
                }
            }
        }
    }

    /// What the file placed from file `f` (whose engine copy is
    /// `source`) at `path` must be: its size, when known, and its digest.
    /// A copy is the engine's file (every anime file is one); a repacked
    /// file is what repacking it again gives. `None` when that cannot be told, as when the engine's
    /// copy is gone or there is no repacker.
    fn expected(
        &self,
        kind: MediaKind,
        source: &Path,
        f: &DownloadFile,
        path: &Path,
    ) -> Option<(u64, ContentHash)> {
        if copied(kind, f, path) {
            return engine_hash(source, f.size).map(|h| (f.size, h));
        }
        match repack::sniff(source).ok()? {
            Format::Zip => engine_hash(source, f.size).map(|h| (f.size, h)),
            format if format.repacked() => {
                let repacker = (self.repackers)()?;
                let done = repacker.repack(source, io::sink(), &|| false).ok()?;
                Some((done.size, done.hash))
            }
            _ => None,
        }
    }

    /// Places the pending images, a folder of pages for each folder of
    /// them in the torrent.
    fn place_images(&self, job: &Job<'_>, files: &[DownloadFile]) -> Result<(), PlaceError> {
        let mut groups: BTreeMap<PathBuf, Vec<&DownloadFile>> = BTreeMap::new();
        for f in files.iter().filter(|f| f.selected) {
            if extension(&f.rel_path).is_some_and(|e| IMAGES.contains(&e.as_str())) {
                let parent = f.rel_path.parent().unwrap_or(Path::new("")).to_owned();
                groups.entry(parent).or_default().push(f);
            }
        }
        let limits = BookLimits::default();
        for (parent, mut group) in groups {
            if !group.iter().any(|f| f.status == FileStatus::Pending) {
                continue;
            }
            group.sort_by(|a, b| {
                reader::natural_cmp(&file_name(&a.rel_path), &file_name(&b.rel_path))
            });
            let too_many = u64::try_from(group.len()).unwrap_or(u64::MAX) > limits.max_entries;
            let (chapter_rel, chapter) = self.chapter_dir(job, &parent, &group)?;
            for (i, f) in group.iter().enumerate() {
                if f.status != FileStatus::Pending {
                    continue;
                }
                let source = job.engine.join(&f.rel_path);
                let ext = extension(&f.rel_path).unwrap_or_default();
                if too_many || !image_readable(&source, f.size, &limits) {
                    self.mark_unreadable(job.download.id, f.index)?;
                    continue;
                }
                let stem = names::page(i, group.len());
                self.place_file(job, f, &chapter, &chapter_rel, &stem, &ext)?;
            }
        }
        Ok(())
    }

    /// The folder of pages for the images of `group`: the one an earlier
    /// run used, or a new one named after the work and the torrent's
    /// folder name.
    fn chapter_dir(
        &self,
        job: &Job<'_>,
        parent: &Path,
        group: &[&DownloadFile],
    ) -> Result<(PathBuf, OwnedFd), PlaceError> {
        let earlier = group.iter().find_map(|f| {
            let path = f.placed.as_ref().map(|p| &p.path).or(f.intent.as_ref())?;
            let mut parts = path.components();
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some(Component::Normal(w)), Some(Component::Normal(c)), Some(_), None)
                    if w == job.work_name =>
                {
                    c.to_str().map(str::to_owned)
                }
                _ => None,
            }
        });
        if let Some(name) = earlier
            && let Ok(fd) = open_dir_at(job.work, &name)
        {
            return Ok((Path::new(job.work_name).join(&name), fd));
        }
        let original = parent
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let stem = names::book_stem(job.work_name, original);
        for n in 1..=names::MAX_SUFFIX {
            let name = names::attempt(&stem, n, "");
            let rel = Path::new(job.work_name).join(&name);
            // A new folder only: a folder of the user's is never filled.
            match rustix::fs::mkdirat(job.work, name.as_str(), Mode::from_raw_mode(0o755)) {
                Ok(()) => {
                    self.store
                        .download_folder_created(MediaKind::Manga, job.root, &rel, now())?;
                    rustix::fs::fsync(job.work).map_err(errno("sync a work folder"))?;
                    let fd = open_dir_at(job.work, &name).map_err(errno("open a page folder"))?;
                    return Ok((rel, fd));
                }
                Err(Errno::EXIST) => {}
                Err(e) => return Err(errno("create a page folder")(e)),
            }
        }
        Err(PlaceError::Io(
            "find a free folder name",
            io::ErrorKind::AlreadyExists,
        ))
    }

    /// Places one file as `<stem>.<ext>` in `dir` (at `dir_rel` from the
    /// downloads folder), or the first free ` (n)` after it: the intent
    /// recorded, the file made, the placement recorded.
    fn place_file(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        dir: &OwnedFd,
        dir_rel: &Path,
        stem: &str,
        ext: &str,
    ) -> Result<(), PlaceError> {
        let source = open_source(&job.engine.join(&f.rel_path), f.size)?;
        self.place_open(job, f, &source, dir, dir_rel, stem, ext)
    }

    /// [`Placement::place_file`] from the engine's file `source`, open
    /// already, as when its first bytes were checked on it.
    #[expect(
        clippy::too_many_arguments,
        reason = "one place for the attempt loop of every kind of file"
    )]
    fn place_open(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        source: &File,
        dir: &OwnedFd,
        dir_rel: &Path,
        stem: &str,
        ext: &str,
    ) -> Result<(), PlaceError> {
        self.place_named(job, f, source, dir, dir_rel, |n| {
            names::attempt(stem, n, ext)
        })
    }

    /// [`Placement::place_open`] under the name `name` gives try `n`
    /// (from 1).
    fn place_named(
        &self,
        job: &Job<'_>,
        f: &DownloadFile,
        source: &File,
        dir: &OwnedFd,
        dir_rel: &Path,
        name: impl Fn(u32) -> String,
    ) -> Result<(), PlaceError> {
        let id = job.download.id;
        for n in 1..=names::MAX_SUFFIX {
            let name = name(n);
            if exists_at(dir, &name) {
                continue;
            }
            let rel = dir_rel.join(&name);
            match self.store.download_intend_placement(id, f.index, &rel) {
                Ok(()) => {}
                // Taken by another record, or the download was removed.
                Err(storage::Error::Invalid(_)) => {
                    if self.gone(id)? {
                        return Err(PlaceError::Gone);
                    }
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
            let part = part_name(id, f.index);
            let Some(hash) = put(source, f.size, dir, &name, &part, self.disk.clones())? else {
                continue;
            };
            return self.record_placed(job, f, dir, &name, rel, hash);
        }
        Err(PlaceError::Io(
            "find a free file name",
            io::ErrorKind::AlreadyExists,
        ))
    }

    fn gone(&self, id: DownloadId) -> Result<bool, PlaceError> {
        Ok(self
            .store
            .download(id)?
            .is_none_or(|d| d.state == DownloadState::Removed))
    }
}

/// What one placement run works on.
struct Job<'a> {
    /// The downloads folder this download is placed into.
    root: &'a Path,
    download: &'a Download,
    engine: &'a Path,
    work: &'a OwnedFd,
    work_name: &'a str,
}

impl LibraryCopy for Placement {
    /// Deletes what placement put in the library for the removed
    /// `download`: each recorded file still as it was placed, then the
    /// folders placement created, once empty. Returns whether nothing is
    /// left to do, so the download's records can go.
    fn delete(&self, download: &Download) -> bool {
        let _busy = self.lock();
        let kind = download.kind;
        // Paths are read against the folder they were placed into, never
        // the setting as it is now. Without one, nothing was placed.
        let Some(root) = download.library_root.as_deref() else {
            return true;
        };
        if !root.is_dir() {
            return false;
        }
        let Ok(files) = self.store.download_files(download.id) else {
            return false;
        };
        // The engine's copy tells an intent-only file; without an engine
        // root for its kind no such file is taken for ours.
        let engine = self
            .roots(kind)
            .map(|(_, engine_root)| engine_root.join(download.info_hash.to_string()));
        let mut done = true;
        let mut folders = BTreeSet::new();
        let mut deleted = false;
        for f in &files {
            let rel = match (&f.placed, &f.intent) {
                (Some(placed), _) => &placed.path,
                (None, Some(intent)) => {
                    remove_part(root, intent, download.id, f.index);
                    intent
                }
                (None, None) => continue,
            };
            folders.extend(
                rel.ancestors()
                    .skip(1)
                    .filter(|a| !a.as_os_str().is_empty())
                    .map(Path::to_owned),
            );
            let removed = if let Some(placed) = &f.placed {
                // A repacked file has a size of its own, not the engine's.
                let size = copied(kind, f, rel).then_some(f.size);
                delete_if(root, rel, |file, meta| {
                    still_placed(file, meta, size, placed)
                })
            } else {
                // Only the intent: ours if it is what placement makes of
                // the engine's copy, told only once a file is there.
                delete_if(root, rel, |file, meta| {
                    engine
                        .as_ref()
                        .and_then(|engine| self.expected(kind, &engine.join(&f.rel_path), f, rel))
                        .is_some_and(|(size, hash)| {
                            meta.len() == size && digest(file, None).is_ok_and(|h| h == hash)
                        })
                })
            };
            match removed {
                Ok(gone) => deleted |= gone,
                Err(e) => {
                    tracing::warn!(
                        "cannot delete a placed file of {}: {}",
                        download.id,
                        e.kind()
                    );
                    done = false;
                }
            }
        }
        let created: BTreeSet<PathBuf> = self
            .store
            .download_folders_created(kind, root)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let mut folders: Vec<PathBuf> = folders
            .into_iter()
            .filter(|f| created.contains(f))
            .collect();
        folders.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
        for folder in folders {
            let gone = remove_empty_dir(root, &folder);
            if gone && let Err(e) = self.store.download_folder_forget(kind, root, &folder) {
                tracing::warn!("cannot forget a removed work folder: {e}");
            }
        }
        if deleted {
            match worker::scan_folder(&self.store, root) {
                Ok(_) => (self.scanned)(),
                Err(e) => tracing::warn!("cannot scan the downloads folder: {e}"),
            }
        }
        done
    }
}

impl Hooks for Placement {
    fn files_complete(&self, download: DownloadId) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("download-place".into())
            .spawn(move || me.run(download));
        if let Err(e) = spawned {
            tracing::error!("cannot place {download}: {e}");
        }
    }

    /// New placements go to the folder the engine root now sits in.
    /// Under the placement lock, so no placement runs with half of it.
    fn root_moved(&self, engine_root: &Path) {
        let _busy = self.lock();
        let downloads = engine_root
            .parent()
            .map_or_else(|| engine_root.to_path_buf(), Path::to_path_buf);
        let mut folders = self.folders.write().unwrap_or_else(PoisonError::into_inner);
        folders.downloads = downloads;
        folders.engine_root = engine_root.to_path_buf();
    }

    /// New anime placements go to the folder the anime engine root now
    /// sits in, as [`Hooks::root_moved`].
    fn anime_root_moved(&self, engine_root: &Path) {
        let _busy = self.lock();
        let downloads = engine_root
            .parent()
            .map_or_else(|| engine_root.to_path_buf(), Path::to_path_buf);
        let mut folders = self.folders.write().unwrap_or_else(PoisonError::into_inner);
        folders.anime = Some(AnimeFolders {
            downloads,
            engine_root: engine_root.to_path_buf(),
        });
    }
}

fn now() -> Timestamp {
    Timestamp::from_system_time(SystemTime::now())
}

/// The work folder an earlier run placed into, from the records.
fn earlier_folder(files: &[DownloadFile]) -> Option<String> {
    files.iter().find_map(|f| {
        let path = f.placed.as_ref().map(|p| &p.path).or(f.intent.as_ref())?;
        match path.components().next()? {
            Component::Normal(name) => name.to_str().map(str::to_owned),
            _ => None,
        }
    })
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

/// Whether the file placed from `f` at `path` took another extension
/// than the engine's file: a RAR, 7z or tar archive repacked, or a ZIP
/// under another name placed as a `.cbz`.
fn renamed(f: &DownloadFile, path: &Path) -> bool {
    extension(&f.rel_path) != extension(path)
}

/// Whether the file placed from `f` at `path` is a copy of the engine's,
/// of its size: every anime file, and a book not renamed.
fn copied(kind: MediaKind, f: &DownloadFile, path: &Path) -> bool {
    kind == MediaKind::Anime || !renamed(f, path)
}

/// Whether the ZIP at `path` is an EPUB, by its `mimetype` entry.
fn is_epub(path: &Path) -> bool {
    let mut head = Vec::with_capacity(58);
    reader::open_file(path)
        .and_then(|f| f.take(58).read_to_end(&mut head))
        .is_ok_and(|_| head.get(30..58) == Some(b"mimetypeapplication/epub+zip".as_slice()))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// The temporary name a copy of file `index` of `id` is written under,
/// hidden from the scanner, and ours by its name alone.
fn part_name(id: DownloadId, index: u32) -> String {
    part_name_of(domain::product::BINARY, id, index)
}

fn part_name_of(binary: &str, id: DownloadId, index: u32) -> String {
    format!(".{binary}-{}-{index}.part", id.raw())
}

/// Deletes a copy's temporary file a crash left next to `intent`, under
/// the current name or the former one (ADR 0036): a crash before the
/// rename left the latter.
fn remove_part(root: &Path, intent: &Path, id: DownloadId, index: u32) {
    let Some(parent) = intent.parent() else {
        return;
    };
    let Ok(dir) = open_rel_dir(root, parent) else {
        return;
    };
    for binary in [domain::product::BINARY, domain::product::FORMER_BINARY] {
        let name = part_name_of(binary, id, index);
        let _ = rustix::fs::unlinkat(&dir, name.as_str(), AtFlags::empty());
    }
}

/// Whether a book opens with the reader's limits and has pages.
fn book_readable(path: &Path) -> bool {
    match reader::open(path, BookLimits::default()) {
        Ok(book) => !book.pages().is_empty(),
        Err(e) => {
            tracing::info!("a downloaded book is not readable: {e}");
            false
        }
    }
}

/// Whether an image is within the book and image limits by its header.
fn image_readable(path: &Path, size: u64, book: &BookLimits) -> bool {
    if size == 0 || size > book.max_entry_size {
        return false;
    }
    let limits = ImageLimits::default();
    let Ok(file) = reader::open_file(path) else {
        return false;
    };
    let Ok(guessed) = image::ImageReader::new(BufReader::new(file)).with_guessed_format() else {
        return false;
    };
    let Ok((width, height)) = guessed.into_dimensions() else {
        return false;
    };
    width > 0
        && height > 0
        && width <= limits.max_side
        && height <= limits.max_side
        && u64::from(width) * u64::from(height) <= limits.max_pixels
}

fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

fn open_dir_at<P: rustix::path::Arg>(parent: &OwnedFd, name: P) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// The folder at `rel` from `root`, each step opened without following
/// a link.
fn open_rel_dir(root: &Path, rel: &Path) -> Result<OwnedFd, Errno> {
    let mut dir = rustix::fs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for part in rel.components() {
        let Component::Normal(name) = part else {
            return Err(Errno::INVAL);
        };
        dir = open_dir_at(&dir, name)?;
    }
    Ok(dir)
}

/// Deletes the file at `rel` from `root` if `ours` says, from the file
/// itself, that it is still Nimbus's. No link is followed on the way, nor
/// at the file, and the name is unlinked only if it still holds the file
/// that was checked. Whether it was deleted; `false` when there is no
/// such file, or it is not ours.
fn delete_if(
    root: &Path,
    rel: &Path,
    ours: impl FnOnce(&File, &std::fs::Metadata) -> bool,
) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let Some(name) = rel.file_name() else {
        return Ok(false);
    };
    let dir = match open_rel_dir(root, rel.parent().unwrap_or(Path::new(""))) {
        Ok(dir) => dir,
        // Gone, or a link or something else in the way: not ours.
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let file = match rustix::fs::openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT | Errno::LOOP | Errno::NXIO) => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || !ours(&file, &meta) {
        return Ok(false);
    }
    // The name may have been given to another file while this one was
    // read: only the one checked goes.
    match rustix::fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(now) if (now.st_dev, now.st_ino) == (meta.dev(), meta.ino()) => {}
        Ok(_) | Err(Errno::NOENT) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    match rustix::fs::unlinkat(&dir, name, AtFlags::empty()) {
        Ok(()) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Removes the folder at `rel` from `root` if it is empty, no link
/// followed on the way. Whether it is gone now.
fn remove_empty_dir(root: &Path, rel: &Path) -> bool {
    let Some(name) = rel.file_name() else {
        return false;
    };
    match open_rel_dir(root, rel.parent().unwrap_or(Path::new(""))) {
        Ok(dir) => matches!(
            rustix::fs::unlinkat(&dir, name, AtFlags::REMOVEDIR),
            Ok(()) | Err(Errno::NOENT)
        ),
        Err(e) => e == Errno::NOENT,
    }
}

/// Whether anything at all, a dangling link included, has `name` in `dir`.
fn exists_at(dir: &OwnedFd, name: &str) -> bool {
    !matches!(
        rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

/// The modification time as the scanner reads it.
fn modified(path: &Path) -> io::Result<Timestamp> {
    let meta = std::fs::symlink_metadata(path)?;
    Ok(meta
        .modified()
        .map_or(Timestamp::EPOCH, Timestamp::from_system_time))
}

/// SHA-256 of what `reader` holds: the scanner's digest.
fn digest(mut reader: impl Read, mut sink: Option<&mut File>) -> io::Result<ContentHash> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        if let Some(out) = sink.as_deref_mut() {
            out.write_all(&buf[..n])?;
        }
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

fn hash_path(path: &Path) -> io::Result<ContentHash> {
    digest(reader::open_file(path)?, None)
}

/// Whether the file at `placed` is what placement makes (`expected`: its
/// size and digest; `None` when that cannot be told, as without the
/// engine's copy), asked only when there is a file. Its digest when it
/// is.
fn ours(
    expected: impl FnOnce() -> Option<(u64, ContentHash)>,
    placed: &Path,
) -> io::Result<Option<ContentHash>> {
    let found = match std::fs::symlink_metadata(placed) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some((size, hash)) = expected() else {
        return Ok(None);
    };
    if found.len() != size {
        return Ok(None);
    }
    Ok((hash_path(placed)? == hash).then_some(hash))
}

/// Whether the open placed file `file` is still what was placed: size
/// (when it is known: a repacked file's is not recorded), modification
/// time and content.
fn still_placed(
    file: &File,
    meta: &std::fs::Metadata,
    size: Option<u64>,
    placed: &PlacedFile,
) -> bool {
    meta.is_file()
        && size.is_none_or(|size| meta.len() == size)
        && meta
            .modified()
            .map_or(Timestamp::EPOCH, Timestamp::from_system_time)
            == placed.modified
        && digest(file, None).is_ok_and(|h| h == placed.hash)
}

/// The digest of the engine's copy at `source`, when it is a file of
/// `size` bytes.
fn engine_hash(source: &Path, size: u64) -> Option<ContentHash> {
    let meta = std::fs::symlink_metadata(source).ok()?;
    if !meta.is_file() || meta.len() != size {
        return None;
    }
    hash_path(source).ok()
}

/// The engine's file at `source`, opened without following a link at
/// its name, which must be a regular file of `size` bytes.
fn open_source(source: &Path, size: u64) -> Result<File, PlaceError> {
    let file = reader::open_file(source).map_err(io_error("open a downloaded file"))?;
    let meta = rustix::fs::fstat(&file).map_err(errno("read a downloaded file"))?;
    if u64::try_from(meta.st_size).ok() != Some(size) {
        return Err(PlaceError::Io(
            "read a downloaded file",
            io::ErrorKind::InvalidData,
        ));
    }
    Ok(file)
}

/// Makes `name` in `dir` a copy of the engine's open file `file` of `size`
/// bytes ([`open_source`]), never over anything, through the temporary
/// `part`: its blocks cloned when `clone` and the file system allow it,
/// else its bytes copied, the digest taken from the same read. Returns
/// its digest, or `None` when the name was taken meanwhile.
fn put(
    mut file: &File,
    size: u64,
    dir: &OwnedFd,
    name: &str,
    part: &str,
    clone: bool,
) -> Result<Option<ContentHash>, PlaceError> {
    file.seek(io::SeekFrom::Start(0))
        .map_err(io_error("read a downloaded file"))?;
    let filled = put_with(dir, name, part, |out| {
        // A clone shares the engine's blocks but not its inode: what the
        // engine writes later is its own (copy on write).
        let cloned = clone && rustix::fs::ioctl_ficlone(&*out, file).is_ok();
        // Every byte of `size` read, and the file made of that size: a
        // source cut short while it is read is never placed, since its
        // record would hold another size than the copy's.
        let mut read = Counted {
            inner: file.take(size),
            count: 0,
        };
        if cloned {
            digest(&mut read, None)
        } else {
            out.set_len(0).and_then(|()| digest(&mut read, Some(out)))
        }
        .and_then(|hash| {
            if read.count != size || out.metadata()?.len() != size {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            out.sync_all()?;
            Ok(Some(hash))
        })
        .map_err(|e| PlaceError::Io("copy a downloaded file", e.kind()))
    })?;
    Ok(match filled {
        Filled::Placed(hash) => Some(hash),
        Filled::Taken | Filled::Refused => None,
    })
}

/// A reader that counts the bytes it gave.
struct Counted<R> {
    inner: R,
    count: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count += n as u64;
        Ok(n)
    }
}

/// What [`put_with`] did.
enum Filled {
    /// The file is in place, with this digest.
    Placed(ContentHash),
    /// The name was taken meanwhile; nothing is left behind.
    Taken,
    /// `fill` refused what it wrote; nothing is left behind.
    Refused,
}

/// Makes `name` in `dir`, never over anything, through the temporary
/// `part`, created new and filled by `fill`, which syncs it and returns
/// its digest, or `None` to throw it away. The folder is synced once the
/// name is taken.
fn put_with(
    dir: &OwnedFd,
    name: &str,
    part: &str,
    fill: impl FnOnce(&mut File) -> Result<Option<ContentHash>, PlaceError>,
) -> Result<Filled, PlaceError> {
    let _ = rustix::fs::unlinkat(dir, part, AtFlags::empty());
    let out = rustix::fs::openat(
        dir,
        part,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o644),
    )
    .map_err(errno("create a file in the library"))?;
    let mut out = File::from(out);
    let unlink_part = || {
        let _ = rustix::fs::unlinkat(dir, part, AtFlags::empty());
    };
    let hash = match fill(&mut out) {
        Ok(Some(hash)) => hash,
        Ok(None) => {
            unlink_part();
            return Ok(Filled::Refused);
        }
        Err(e) => {
            unlink_part();
            return Err(e);
        }
    };
    drop(out);
    match rustix::fs::renameat_with(dir, part, dir, name, RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(Errno::EXIST) => {
            unlink_part();
            return Ok(Filled::Taken);
        }
        // A file system without the flag: a hard link of the temporary
        // file fails the same way on a taken name.
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            let linked = rustix::fs::linkat(dir, part, dir, name, AtFlags::empty());
            unlink_part();
            match linked {
                Ok(()) => {}
                Err(Errno::EXIST) => return Ok(Filled::Taken),
                Err(e) => return Err(errno("place a copied file")(e)),
            }
        }
        Err(e) => {
            unlink_part();
            return Err(errno("place a copied file")(e));
        }
    }
    rustix::fs::fsync(dir).map_err(errno("sync a work folder"))?;
    Ok(Filled::Placed(hash))
}
