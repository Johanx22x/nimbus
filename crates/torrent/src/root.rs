// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine roots: one folder per torrent, and the saved state that
//! lets the next start resume.
//!
//! ```text
//! <root>/                 0700, ours, checked when it exists
//!   <info hash>/          one per torrent, created empty by us
//!   <info hash>.part/     a copy coming in from another root (a move)
//!   .state/               0700
//!     <info hash>.torrent the validated metainfo (Metainfo::to_torrent)
//!     <info hash>.state   selected files, the paused flag, the upload
//!                         and seeding counts, the torrent's own seeding
//!                         limits, and whether it finished seeding
//!     <info hash>.move    the journal of a move out of this root
//!     <info hash>.verified the pieces of a complete torrent and its
//!                         files' stamps (crate::verified); read and
//!                         deleted on start
//! ```
//!
//! Each root keeps the state of its own torrents, so a root on a disk
//! that is away takes its torrents with it, and a torrent moves between
//! roots with its state ([`relocate`]). A move is journalled in the root
//! it leaves; the folder appearing under its own name in the root it goes
//! to is the commit. [`RootSet::recover`] finishes a committed move and
//! undoes one that was not, on the next start.
//!
//! The state is ours rather than the engine's: librqbit's own session
//! file re-adds every torrent it lists on start, with overwrite on, so a
//! folder the user removed would be downloaded again without a word (the
//! M2 plan's flow F7 wants it marked failed). Its fast-resume bitfields
//! need that same session store, so ours are kept here too: the
//! `.verified` record of [`crate::verified`], which our librqbit patch
//! hands over. Without one, a start checks every piece on disk again.
//!
//! Every path here is built from the root and an info hash in hex, never
//! from a torrent's names. A torrent folder is accepted only when it is a
//! real folder directly in the root: a symlink put in its place is
//! refused, not followed (spike S3, finding 15).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use domain::download::InfoHash;
use platform::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use sha2::{Digest as _, Sha256};

use crate::engine::{CACHE_IN_LIBRARY, EngineError, FREE_SPACE_MARGIN, RootKind, Roots};
use crate::metainfo::Metainfo;
use crate::seeding::{Ratio, SeedEnd, SeedLimits};

/// The hidden folder holding the saved state. Hex names never start with
/// a dot, so it cannot clash with a torrent's folder.
const STATE_DIR: &str = ".state";
/// The peer blocklist, there only while a session starts.
const BLOCKLIST: &str = "blocked-networks";
/// First line of a state file.
const STATE_HEADER: &str = "teno-engine-state 2"; // Format tag: keeps the former name (ADR 0036).
/// First line of a state file written before the seeding counts: read
/// back with zero counts and the default limits.
const STATE_HEADER_V1: &str = "teno-engine-state 1"; // Format tag: keeps the former name (ADR 0036).
/// Largest state file read back: the selection of 10,000 files fits.
const MAX_STATE_BYTES: u64 = 128 * 1024;
/// First line of a move journal; the second names the kind of root it
/// goes to, the third that root's canonical path, its bytes in hex.
const MOVE_HEADER: &str = "teno-engine-move 2"; // Format tag: keeps the former name (ADR 0036).
/// Largest move journal read back: a path of `PATH_MAX` bytes fits.
const MAX_MOVE_BYTES: u64 = 16 * 1024;
/// Suffix of a copy coming in from another root.
const PART_SUFFIX: &str = ".part";
/// Read and write size of a copy between roots.
const COPY_CHUNK: usize = 1024 * 1024;

/// The saved part of one torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Saved {
    pub metainfo: Metainfo,
    pub selected: Vec<usize>,
    pub paused: bool,
    /// Bytes uploaded, over every run.
    pub uploaded: u64,
    /// Time spent seeding, over every run.
    pub seeding: Duration,
    /// The torrent's own seeding limits; `None` follows the engine's.
    pub limits: Option<SeedLimits>,
    /// Set once seeding is over: the torrent is never started again.
    pub finished: Option<SeedEnd>,
}

impl Saved {
    /// The limits it follows: its own, or `default` as it applies to it
    /// ([`SeedLimits::default_for`]).
    pub fn limits_or(&self, default: SeedLimits) -> SeedLimits {
        self.limits
            .unwrap_or_else(|| default.default_for(self.metainfo.private))
    }

    /// Whether it has no ratio limit only because it is private: it
    /// follows `default`, which [`SeedLimits::waives_ratio`] for it.
    pub fn ratio_waived(&self, default: SeedLimits) -> bool {
        self.limits.is_none() && default.waives_ratio(self.metainfo.private)
    }

    /// A torrent just added: nothing uploaded or seeded yet.
    pub fn new(
        metainfo: Metainfo,
        selected: Vec<usize>,
        paused: bool,
        limits: Option<SeedLimits>,
    ) -> Self {
        Self {
            metainfo,
            selected,
            paused,
            uploaded: 0,
            seeding: Duration::ZERO,
            limits,
            finished: None,
        }
    }
}

/// What [`Root::load`] found for one torrent.
#[derive(Debug)]
pub(crate) struct Loaded {
    pub info_hash: InfoHash,
    /// The state, or `None` when it could not be read back.
    pub saved: Option<Saved>,
    /// Whether the torrent's folder is there and ours.
    pub folder_ok: bool,
}

/// A checked engine root.
#[derive(Debug, Clone)]
pub(crate) struct Root {
    path: PathBuf,
}

impl Root {
    /// Opens the root, creating it (0700) when missing. An existing one
    /// must be a real folder, owned by us, closed to group and others.
    pub fn open(path: &Path) -> Result<Self, EngineError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| EngineError::Io("create the download folder", e.kind()))?;
        }
        match platform::fs::create_private_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(EngineError::Io("create the engine folder", e.kind())),
        }
        check_private_dir(path)?;
        let path = fs::canonicalize(path)
            .map_err(|e| EngineError::Io("resolve the engine folder", e.kind()))?;
        let root = Self { path };
        let state = root.state_dir();
        match platform::fs::create_private_dir(&state) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(EngineError::Io("create the state folder", e.kind())),
        }
        check_private_dir(&state)?;
        Ok(root)
    }

    /// The root, canonical.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn state_dir(&self) -> PathBuf {
        self.path.join(STATE_DIR)
    }

    /// Where a torrent's folder is, whether or not it exists.
    pub fn folder(&self, hash: InfoHash) -> PathBuf {
        self.path.join(hash.to_string())
    }

    /// Creates a torrent's folder, empty. Something already there is
    /// refused, even an empty folder: a leftover must be removed first.
    pub fn create_folder(&self, hash: InfoHash) -> Result<PathBuf, EngineError> {
        let folder = self.folder(hash);
        match DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(EngineError::FolderExists);
            }
            Err(e) => return Err(EngineError::Io("create the download's folder", e.kind())),
        }
        self.verify_folder(hash)?;
        Ok(folder)
    }

    /// Checks that a torrent's folder is a real folder directly in the
    /// root, so the engine writes nowhere else.
    pub fn verify_folder(&self, hash: InfoHash) -> Result<PathBuf, EngineError> {
        let folder = self.folder(hash);
        let meta = fs::symlink_metadata(&folder)
            .map_err(|e| EngineError::Io("open the download's folder", e.kind()))?;
        if !meta.file_type().is_dir() {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is not a folder",
            ));
        }
        let access = platform::fs::access(&folder, &meta)
            .map_err(|e| EngineError::Io("open the download's folder", e.kind()))?;
        if !access.owned_by_me || access.open_to_others {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is not ours or open to others",
            ));
        }
        let canonical = fs::canonicalize(&folder)
            .map_err(|e| EngineError::Io("resolve the download's folder", e.kind()))?;
        if canonical != folder || canonical.parent() != Some(self.path.as_path()) {
            return Err(EngineError::UnsafeRoot(
                "a download's folder is outside the root",
            ));
        }
        Ok(folder)
    }

    /// Deletes a torrent's folder. A symlink in its place is removed
    /// itself, never followed. Returns whether there was anything.
    pub fn remove_folder(&self, hash: InfoHash) -> Result<bool, EngineError> {
        let folder = self.folder(hash);
        let meta = match fs::symlink_metadata(&folder) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(EngineError::Io("open the download's folder", e.kind())),
        };
        // `remove_dir_all` does not follow symlinks inside the folder.
        let result = if meta.file_type().is_dir() {
            fs::remove_dir_all(&folder)
        } else {
            fs::remove_file(&folder)
        };
        result.map_err(|e| EngineError::Io("delete the download's folder", e.kind()))?;
        Ok(true)
    }

    /// Bytes free for us on the root's file system.
    pub fn free_bytes(&self) -> Result<u64, EngineError> {
        platform::fs::free_bytes(&self.path)
            .map_err(|e| EngineError::Io("read the free space", e.kind()))
    }

    /// Refuses to go on unless `needed` bytes plus
    /// [`FREE_SPACE_MARGIN`] are free.
    pub fn check_space(&self, needed: u64) -> Result<(), EngineError> {
        let available = self.free_bytes()?;
        if needed.saturating_add(FREE_SPACE_MARGIN) > available {
            return Err(EngineError::NoSpace { needed, available });
        }
        Ok(())
    }

    /// Writes the peer blocklist librqbit reads at start, returning its
    /// path. Its name has no `.state` suffix, so [`Root::load`] skips it.
    pub fn write_blocklist(&self, text: &str) -> Result<PathBuf, EngineError> {
        let dir = self.state_dir();
        let path = dir.join(BLOCKLIST);
        write_atomic(&dir, &path, text.as_bytes())?;
        Ok(path)
    }

    /// Deletes the blocklist once the session has read it.
    pub fn remove_blocklist(&self) {
        let _ = fs::remove_file(self.state_dir().join(BLOCKLIST));
    }

    /// Saves a torrent's state: the metainfo once, the state file each
    /// time. Each file is written whole to a temporary name, synced, and
    /// renamed over the old one.
    pub fn save(&self, saved: &Saved) -> Result<(), EngineError> {
        let hash = saved.metainfo.info_hashes.primary();
        let dir = self.state_dir();
        let torrent = dir.join(format!("{hash}.torrent"));
        if !torrent.exists() {
            write_atomic(&dir, &torrent, &saved.metainfo.to_torrent())?;
        }
        let text = state_text(saved);
        write_atomic(&dir, &dir.join(format!("{hash}.state")), text.as_bytes())
    }

    /// Saves the verified-pieces record of a torrent ([`crate::verified`]).
    pub fn save_verified(&self, hash: InfoHash, text: &str) -> Result<(), EngineError> {
        let dir = self.state_dir();
        write_atomic(&dir, &dir.join(format!("{hash}.verified")), text.as_bytes())
    }

    /// Every verified-pieces record in the root, each deleted as it is
    /// read, so none outlives the start that read it. One that cannot be
    /// read, or is over [`crate::verified::MAX_RECORD_BYTES`], is deleted
    /// and left out; so is one that cannot be deleted, as it might be read
    /// again after a run that does not end cleanly.
    pub fn take_verified(&self) -> Vec<(InfoHash, Vec<u8>)> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.state_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(prefix) = name.strip_suffix(".verified") else {
                // A record cut short as it was written.
                if name.ends_with(".verified.tmp") {
                    let _ = fs::remove_file(&path);
                }
                continue;
            };
            let text = read_capped(&path, crate::verified::MAX_RECORD_BYTES);
            if fs::remove_file(&path).is_err() {
                continue;
            }
            if let (Some(hash), Some(text)) = (own_hash(prefix), text) {
                out.push((hash, text));
            }
        }
        out
    }

    /// Forgets a torrent's state. Missing files are fine.
    pub fn forget(&self, hash: InfoHash) -> Result<bool, EngineError> {
        let dir = self.state_dir();
        let mut any = false;
        // The state file first: without it, a leftover .torrent is ignored.
        for name in [
            format!("{hash}.state"),
            format!("{hash}.torrent"),
            format!("{hash}.verified"),
        ] {
            match fs::remove_file(dir.join(name)) {
                Ok(()) => any = true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(EngineError::Io("delete the download's state", e.kind())),
            }
        }
        Ok(any)
    }

    /// Every saved torrent, in hash order. A state file that cannot be
    /// read back is reported with `saved: None`, not skipped, so the user
    /// sees it.
    pub fn load(&self) -> Result<Vec<Loaded>, EngineError> {
        let entries = fs::read_dir(self.state_dir())
            .map_err(|e| EngineError::Io("read the state folder", e.kind()))?;
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| EngineError::Io("read the state folder", e.kind()))?;
            let name = entry.file_name();
            // Only names we write: lowercase hex of a v1 or v2 hash.
            let Some(info_hash) = name
                .to_str()
                .and_then(|n| n.strip_suffix(".state"))
                .and_then(own_hash)
            else {
                continue;
            };
            let saved = self.read_saved(info_hash);
            let folder_ok = self.verify_folder(info_hash).is_ok();
            out.push(Loaded {
                info_hash,
                saved,
                folder_ok,
            });
        }
        out.sort_by_key(|l| l.info_hash);
        Ok(out)
    }

    /// The saved state of a torrent, if it reads back.
    pub fn read_saved(&self, hash: InfoHash) -> Option<Saved> {
        let dir = self.state_dir();
        let text = read_capped(&dir.join(format!("{hash}.state")), MAX_STATE_BYTES)?;
        let bytes = read_capped(
            &dir.join(format!("{hash}.torrent")),
            u64::try_from(Metainfo::SAVED_LIMITS.max_bytes).ok()?,
        )?;
        let metainfo = read_torrent(&bytes)?;
        if metainfo.info_hashes.primary() != hash {
            return None;
        }
        parse_state(&text, metainfo)
    }
}

impl Root {
    /// Whether a torrent's state file is there, readable or not.
    pub fn has_state(&self, hash: InfoHash) -> bool {
        fs::symlink_metadata(self.state_dir().join(format!("{hash}.state"))).is_ok()
    }

    /// Where a copy coming in from another root is made.
    fn part_folder(&self, hash: InfoHash) -> PathBuf {
        self.path.join(format!("{hash}{PART_SUFFIX}"))
    }

    fn move_journal(&self, hash: InfoHash) -> PathBuf {
        self.state_dir().join(format!("{hash}.move"))
    }

    /// Records that `hash` is leaving this root for `dest`, of kind `to`:
    /// the kind and the folder, so a start whose root of that kind is
    /// another folder does not settle the move there.
    fn write_move(&self, hash: InfoHash, to: RootKind, dest: &Root) -> Result<(), EngineError> {
        let mut text = format!("{MOVE_HEADER}\n{to}\n");
        text.push_str(&path_hex(&dest.path));
        text.push('\n');
        write_atomic(&self.state_dir(), &self.move_journal(hash), text.as_bytes())
    }

    /// The kind and the folder of the root a journalled move of `hash`
    /// goes to; `None` when there is no journal, or it does not read back.
    fn read_move(&self, hash: InfoHash) -> Option<(RootKind, PathBuf)> {
        let bytes = read_capped(&self.move_journal(hash), MAX_MOVE_BYTES)?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let mut lines = text.lines();
        if lines.next()? != MOVE_HEADER {
            return None;
        }
        let to = RootKind::from_name(lines.next()?)?;
        let hex = lines.next()?;
        if hex.is_empty() || lines.next().is_some() {
            return None;
        }
        Some((to, path_from_hex(hex)?))
    }

    /// Drops the journal of a move of `hash` out of this root.
    pub fn clear_move(&self, hash: InfoHash) -> Result<(), EngineError> {
        match fs::remove_file(self.move_journal(hash)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(EngineError::Io("finish moving a download", e.kind())),
        }
    }

    /// The torrents with a move journal here, in hash order.
    fn moves(&self) -> Vec<InfoHash> {
        let mut out: Vec<InfoHash> = fs::read_dir(self.state_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                own_hash(name.to_str()?.strip_suffix(".move")?)
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// Deletes a copy left coming in. Returns whether there was one.
    fn remove_part(&self, hash: InfoHash) -> Result<bool, EngineError> {
        remove_entry(&self.part_folder(hash))
            .map_err(|e| EngineError::Io("delete an unfinished copy", e.kind()))
    }

    /// Deletes everything in the root that is not a torrent of `keep`:
    /// folders without a state, unfinished copies, and in the state
    /// folder whatever no torrent of `keep` or move under way names. For
    /// the stream cache only, which is ours alone (ADR 0026); a library
    /// root's leftovers are never deleted on their own. Links are
    /// removed, never followed. Returns how many entries went.
    pub fn sweep(&self, keep: &BTreeSet<InfoHash>) -> usize {
        let moving: BTreeSet<InfoHash> = self.moves().into_iter().collect();
        let mut gone = 0;
        for entry in fs::read_dir(&self.path).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let kept = name
                .to_str()
                .is_some_and(|n| n == STATE_DIR || own_hash(n).is_some_and(|h| keep.contains(&h)));
            if !kept && remove_entry(&entry.path()).unwrap_or(false) {
                gone += 1;
            }
        }
        for entry in fs::read_dir(self.state_dir())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let kept = name.to_str().is_some_and(|n| {
                n == BLOCKLIST
                    || [".state", ".torrent"].iter().any(|suffix| {
                        n.strip_suffix(suffix)
                            .and_then(own_hash)
                            .is_some_and(|h| keep.contains(&h))
                    })
                    || n.strip_suffix(".move")
                        .and_then(own_hash)
                        .is_some_and(|h| moving.contains(&h))
            });
            if !kept && remove_entry(&entry.path()).unwrap_or(false) {
                gone += 1;
            }
        }
        gone
    }
}

/// The hash a name of ours stands for: lowercase hex of a v1 or v2 hash,
/// exactly as [`InfoHash`]'s `Display` writes it.
fn own_hash(name: &str) -> Option<InfoHash> {
    let hash = name.parse::<InfoHash>().ok()?;
    (hash.to_string() == name).then_some(hash)
}

/// Deletes a file, a link or a folder with all in it, never following a
/// link. Returns whether there was anything.
fn remove_entry(path: &Path) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

/// The roots an engine runs on, checked.
#[derive(Debug, Clone)]
pub(crate) struct RootSet {
    /// Every kind given, in [`RootKind::ALL`] order. Two library kinds
    /// may share one folder; they then share one [`Root`].
    roots: Vec<(RootKind, Root)>,
}

impl RootSet {
    /// Opens every root of `roots`, after checking that none is inside
    /// another and that the cache is in no library folder, before any is
    /// created.
    pub fn open(roots: &Roots) -> Result<Self, EngineError> {
        let resolved: Vec<(RootKind, PathBuf)> = roots
            .iter()
            .map(|(kind, path)| Ok((kind, resolve(path)?)))
            .collect::<Result<_, EngineError>>()?;
        if resolved.is_empty() {
            return Err(EngineError::Settings("no download folder"));
        }
        check_overlap(&resolved)?;
        let mut out: Vec<(RootKind, Root)> = Vec::new();
        for (kind, path) in &resolved {
            let root = match resolved.iter().zip(&out).find(|((_, p), _)| p == path) {
                Some((_, (_, shared))) => shared.clone(),
                None => Root::open(path)?,
            };
            out.push((*kind, root));
        }
        Ok(Self { roots: out })
    }

    /// The root of `kind`.
    pub fn get(&self, kind: RootKind) -> Result<&Root, EngineError> {
        self.roots
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, root)| root)
            .ok_or(EngineError::NoRoot(kind))
    }

    /// The first root: librqbit's default folder, never used, as every
    /// torrent has its own, and where its blocklist is written.
    pub fn first(&self) -> &Root {
        &self.roots[0].1
    }

    /// Each folder once, with the first kind that names it.
    fn distinct(&self) -> impl Iterator<Item = (RootKind, &Root)> {
        self.roots
            .iter()
            .enumerate()
            .filter(|(i, (_, root))| {
                !self.roots[..*i]
                    .iter()
                    .any(|(_, other)| other.path == root.path)
            })
            .map(|(_, (kind, root))| (*kind, root))
    }

    /// Each folder once.
    pub fn each(&self) -> Vec<Root> {
        self.distinct().map(|(_, root)| root.clone()).collect()
    }

    /// Whether `a` and `b` are the same folder.
    pub fn same(&self, a: RootKind, b: RootKind) -> bool {
        match (self.get(a), self.get(b)) {
            (Ok(a), Ok(b)) => a.path == b.path,
            _ => false,
        }
    }

    /// Finishes or undoes every move an earlier run left journalled
    /// ([`relocate`]): a move whose folder is in place in the root it went
    /// to is finished, any other undone. A move to a root this run does
    /// not have, or has on another folder, waits for a run that has it.
    /// Returns the torrents it
    /// could not settle, which stay where the journal left them.
    pub fn recover(&self) -> Vec<InfoHash> {
        let mut unsettled = Vec::new();
        for (_, from) in self.distinct() {
            for hash in from.moves() {
                let Some((to, path)) = from.read_move(hash) else {
                    // Not ours to read: the torrent stays where it is.
                    if from.clear_move(hash).is_err() {
                        unsettled.push(hash);
                    }
                    continue;
                };
                // A root of that kind on another folder is not where it
                // went: the move waits for a start on that folder.
                let Some(dest) = self.get(to).ok().filter(|dest| dest.path == path) else {
                    unsettled.push(hash);
                    continue;
                };
                if settle(from, dest, hash).is_err() {
                    unsettled.push(hash);
                }
            }
        }
        unsettled
    }

    /// Every saved torrent of every root, with the root it is in, in
    /// root then hash order. A torrent saved in two roots, which only
    /// someone else's hand leaves, is taken from the one whose folder is
    /// there, else the first; the other is left on disk, unseen.
    pub fn load(&self) -> Result<Vec<(RootKind, Loaded)>, EngineError> {
        let mut out: Vec<(RootKind, Loaded)> = Vec::new();
        for (kind, root) in self.distinct() {
            for loaded in root.load()? {
                match out
                    .iter_mut()
                    .find(|(_, l)| l.info_hash == loaded.info_hash)
                {
                    Some(seen) if !seen.1.folder_ok && loaded.folder_ok => *seen = (kind, loaded),
                    Some(_) => {}
                    None => out.push((kind, loaded)),
                }
            }
        }
        Ok(out)
    }
}

/// Settles one journalled move of `hash` from `from` to `dest`.
fn settle(from: &Root, dest: &Root, hash: InfoHash) -> Result<(), EngineError> {
    if dest.has_state(hash) {
        // Saved in its new root: only the old one is left to clear.
        from.forget(hash)?;
        from.remove_folder(hash)?;
    } else if fs::symlink_metadata(dest.folder(hash)).is_ok_and(|m| m.file_type().is_dir()) {
        // In place, whole (a copy is renamed in only once verified), but
        // not saved there yet.
        let saved = from.read_saved(hash).ok_or(EngineError::Io(
            "finish moving a download",
            io::ErrorKind::InvalidData,
        ))?;
        dest.save(&saved)?;
        from.forget(hash)?;
        from.remove_folder(hash)?;
    }
    // Committed or not, no copy is coming in any more.
    dest.remove_part(hash)?;
    from.clear_move(hash)
}

/// `path` made absolute and resolved through every folder of it that
/// exists, links included, so roots can be compared before they are
/// created. A `..` in the part that does not exist yet is refused.
fn resolve(path: &Path) -> Result<PathBuf, EngineError> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|e| EngineError::Io("resolve the download folder", e.kind()))?
            .join(path)
    };
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(found) = fs::canonicalize(existing) {
            let mut out = found;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Ok(out);
        }
        match existing.components().next_back() {
            Some(Component::Normal(part)) => rest.push(part.to_owned()),
            _ => {
                return Err(EngineError::UnsafeRoot(
                    "a download folder's path is not plain",
                ));
            }
        }
        existing = existing.parent().ok_or(EngineError::UnsafeRoot(
            "a download folder's path is not plain",
        ))?;
    }
}

/// No root inside another (two library kinds may share one), and the
/// cache neither inside a library folder (the folder a library root is
/// in) nor holding one.
fn check_overlap(roots: &[(RootKind, PathBuf)]) -> Result<(), EngineError> {
    let cache = roots.iter().find(|(kind, _)| !kind.is_library());
    if let Some((_, cache)) = cache {
        for (_, root) in roots.iter().filter(|(kind, _)| kind.is_library()) {
            let library = root.parent().unwrap_or(root);
            if cache.starts_with(library) || library.starts_with(cache) {
                return Err(EngineError::UnsafeRoot(CACHE_IN_LIBRARY));
            }
        }
    }
    for (i, (kind_a, a)) in roots.iter().enumerate() {
        for (kind_b, b) in &roots[i + 1..] {
            let shared = a == b && kind_a.is_library() && kind_b.is_library();
            if !shared && (a.starts_with(b) || b.starts_with(a)) {
                return Err(EngineError::UnsafeRoot("two download folders overlap"));
            }
        }
    }
    Ok(())
}

/// How [`relocate`] moves a torrent's folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Transfer {
    /// A rename, or a verified copy when the roots are on two file
    /// systems.
    #[default]
    Auto,
    /// Always the verified copy, as between two file systems: for tests.
    #[cfg_attr(
        not(any(test, feature = "test-support")),
        expect(dead_code, reason = "only tests copy on one file system")
    )]
    Copy,
}

/// Moves the torrent of `saved` from `from` to `to` (of kind `to_kind`),
/// folder and state, journalled so a crash at any step is settled by
/// [`RootSet::recover`]:
///
/// 1. the journal, in `from`;
/// 2. a copy, when the roots are on two file systems (or `transfer` asks
///    for one): to `<hash>.part` in `to`, every file read back and
///    compared with its original;
/// 3. the folder in place in `to`, renamed there (the commit);
/// 4. the state saved in `to`;
/// 5. the state forgotten in `from`, and a copied folder's original
///    deleted;
/// 6. the journal cleared.
///
/// Nothing is written before the checks pass: `from`'s folder ours,
/// nothing at its place in `to`. A failure before the commit undoes what
/// was done, and the torrent is where it was; after it, the torrent is
/// in `to` and the rest is settled at once or on the next start
/// ([`Moved::committed`]).
pub(crate) fn relocate(
    from: &Root,
    to: &Root,
    to_kind: RootKind,
    saved: &Saved,
    transfer: Transfer,
) -> Result<(), Moved> {
    relocate_until(from, to, to_kind, saved, transfer, usize::MAX)
}

/// Why [`relocate`] failed, and whether the torrent is in its new root.
#[derive(Debug)]
pub(crate) struct Moved {
    /// What failed.
    pub error: EngineError,
    /// Whether the folder was in place in the new root: the torrent is
    /// there, whatever is left to settle.
    pub committed: bool,
}

impl Moved {
    fn before(error: EngineError) -> Self {
        Self {
            error,
            committed: false,
        }
    }
}

/// [`relocate`], stopped after `steps` steps as a crash would stop it.
fn relocate_until(
    from: &Root,
    to: &Root,
    to_kind: RootKind,
    saved: &Saved,
    transfer: Transfer,
    steps: usize,
) -> Result<(), Moved> {
    let hash = saved.metainfo.info_hashes.primary();
    let source = from.verify_folder(hash).map_err(Moved::before)?;
    let target = to.folder(hash);
    if fs::symlink_metadata(&target).is_ok() || to.has_state(hash) {
        return Err(Moved::before(EngineError::FolderExists));
    }
    // Ours, from a move that never got this far.
    to.remove_part(hash).map_err(Moved::before)?;
    from.write_move(hash, to_kind, to).map_err(Moved::before)?;
    if steps == 1 {
        return Ok(());
    }
    let undo = |error: EngineError| {
        let _ = to.remove_part(hash);
        let _ = from.clear_move(hash);
        Moved::before(error)
    };
    let renamed = match transfer {
        Transfer::Auto => match rename_noreplace(&source, &target) {
            Ok(()) => true,
            // Two file systems, or two mounts of one.
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => false,
            // Made there since the check.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(undo(EngineError::FolderExists));
            }
            Err(e) => {
                return Err(undo(EngineError::Io(
                    "move the download's folder",
                    e.kind(),
                )));
            }
        },
        Transfer::Copy => false,
    };
    if !renamed {
        let part = to.part_folder(hash);
        tree_bytes(&source)
            .and_then(|bytes| to.check_space(bytes))
            .and_then(|()| copy_verified(&source, &part))
            .map_err(undo)?;
        if steps == 2 {
            return Ok(());
        }
        rename_noreplace(&part, &target).map_err(|e| {
            undo(if e.kind() == io::ErrorKind::AlreadyExists {
                EngineError::FolderExists
            } else {
                EngineError::Io("move the download's folder", e.kind())
            })
        })?;
    }
    let after = |error: EngineError| Moved {
        error,
        committed: true,
    };
    platform::fs::sync_dir(to.path())
        .map_err(|e| after(EngineError::Io("move the download's folder", e.kind())))?;
    if steps <= 3 {
        return Ok(());
    }
    to.save(saved).map_err(after)?;
    if steps == 4 {
        return Ok(());
    }
    from.forget(hash).map_err(after)?;
    from.remove_folder(hash).map_err(after)?;
    if steps == 5 {
        return Ok(());
    }
    from.clear_move(hash).map_err(after)
}

/// Renames `from` to `to`, refusing to replace anything there, as an
/// empty folder a plain rename would replace (`RENAME_NOREPLACE`). On a
/// file system without the flag, a plain rename: a folder there is then
/// replaced only when empty.
#[cfg(unix)]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags};
    use rustix::io::Errno;
    match rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => fs::rename(from, to),
        Err(e) => Err(e.into()),
    }
}

/// Renames `from` to `to`, refusing to replace anything there, an empty
/// folder included: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`
/// (`std::fs::rename` asks for the replace). Within one volume only;
/// across two it fails with [`io::ErrorKind::CrossesDevices`], and the
/// move copies. A folder with a file open in it cannot be renamed on
/// Windows: the move then fails, and the torrent stays where it was.
#[cfg(not(unix))]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    platform::fs::rename_noreplace(from, to)
}

/// Settles a move [`relocate`] committed but did not finish, as the next
/// start would.
pub(crate) fn settle_now(from: &Root, to: &Root, hash: InfoHash) -> Result<(), EngineError> {
    settle(from, to, hash)
}

/// The bytes of the regular files under `dir`, links not followed.
fn tree_bytes(dir: &Path) -> Result<u64, EngineError> {
    let io = |e: io::Error| EngineError::Io("read the download's folder", e.kind());
    let mut total = 0u64;
    let mut stack = vec![dir.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).map_err(io)? {
            let entry = entry.map_err(io)?;
            let meta = fs::symlink_metadata(entry.path()).map_err(io)?;
            if meta.file_type().is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Copies the torrent folder `from` to `to`, which must not exist:
/// folders 0700, files 0600, each synced, then read back and compared
/// with its original by SHA-256. A link or anything but a folder or a
/// regular file inside is refused, never followed. On failure, what was
/// copied is deleted and the original left as it is.
fn copy_verified(from: &Path, to: &Path) -> Result<(), EngineError> {
    let result = copy_tree(from, to);
    if result.is_err() {
        let _ = remove_entry(to);
    }
    result
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), EngineError> {
    let io = |e: io::Error| EngineError::Io("copy the download's files", e.kind());
    let mut stack = vec![(from.to_owned(), to.to_owned())];
    while let Some((source, target)) = stack.pop() {
        DirBuilder::new().mode(0o700).create(&target).map_err(io)?;
        for entry in fs::read_dir(&source).map_err(io)? {
            let entry = entry.map_err(io)?;
            let (src, dst) = (entry.path(), target.join(entry.file_name()));
            let kind = fs::symlink_metadata(&src).map_err(io)?.file_type();
            if kind.is_dir() {
                stack.push((src, dst));
            } else if kind.is_file() {
                let written = copy_file(&src, &dst).map_err(io)?;
                if digest(&dst).map_err(io)? != written {
                    return Err(EngineError::Io(
                        "copy the download's files",
                        io::ErrorKind::InvalidData,
                    ));
                }
            } else {
                return Err(EngineError::UnsafeRoot(
                    "a download's folder holds a link or a special file",
                ));
            }
        }
        platform::fs::sync_dir(&target).map_err(io)?;
    }
    Ok(())
}

/// Copies one file, synced, and returns the SHA-256 of what was read.
/// The source is opened without following a link in its place.
fn copy_file(from: &Path, to: &Path) -> io::Result<[u8; 32]> {
    let mut source = open_no_follow(from)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; COPY_CHUNK];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        target.write_all(&buffer[..n])?;
    }
    target.sync_all()?;
    Ok(hasher.finalize().into())
}

/// Opens a file to read, refusing a link in its place (`O_NOFOLLOW`).
#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    use platform::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(path)
}

/// Opens a file to read, refusing a link in its place
/// ([`platform::fs::open_no_follow`]).
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<File> {
    platform::fs::open_no_follow(path)
}

/// A path as the journal of a move writes it: on Unix its bytes, two
/// hex digits each, so any name reads back.
#[cfg(unix)]
fn path_hex(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut out = String::new();
    for byte in path.as_os_str().as_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// A path as the journal of a move writes it: on Windows its UTF-16
/// units, four hex digits each, so a name that is not valid Unicode (a
/// lone surrogate) reads back too.
#[cfg(not(unix))]
fn path_hex(path: &Path) -> String {
    use std::os::windows::ffi::OsStrExt as _;
    let mut out = String::new();
    for unit in path.as_os_str().encode_wide() {
        let _ = write!(out, "{unit:04x}");
    }
    out
}

/// The path [`path_hex`] wrote; `None` for anything else.
#[cfg(unix)]
fn path_from_hex(hex: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// The path [`path_hex`] wrote; `None` for anything else.
#[cfg(not(unix))]
fn path_from_hex(hex: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    if !hex.len().is_multiple_of(4) {
        return None;
    }
    let units = hex
        .as_bytes()
        .chunks(4)
        .map(|unit| u16::from_str_radix(std::str::from_utf8(unit).ok()?, 16).ok())
        .collect::<Option<Vec<u16>>>()?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(&units)))
}

/// The SHA-256 of a file, read back from the disk.
fn digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; COPY_CHUNK];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().into())
}

/// A saved .torrent, read back as untrusted as the first time, but
/// without the `piece layers` [`Metainfo::to_torrent`] does not keep.
pub(crate) fn read_torrent(bytes: &[u8]) -> Option<Metainfo> {
    Metainfo::from_saved(bytes).ok()
}

/// The state file [`Root::save`] writes for `saved`.
pub(crate) fn state_text(saved: &Saved) -> String {
    let mut text = String::new();
    text.push_str(STATE_HEADER);
    text.push('\n');
    text.push_str("selected");
    for i in &saved.selected {
        text.push(' ');
        text.push_str(&i.to_string());
    }
    text.push('\n');
    text.push_str(if saved.paused {
        "paused 1\n"
    } else {
        "paused 0\n"
    });
    let _ = writeln!(text, "uploaded {}", saved.uploaded);
    let _ = writeln!(text, "seeding {}", saved.seeding.as_secs());
    let _ = writeln!(text, "limits {}", limits_text(saved.limits));
    let _ = writeln!(text, "finished {}", finished_text(saved.finished));
    text
}

/// A state file read back for `metainfo`, in format 1 or 2; `None` when
/// anything in it is odd, since it is not guessed at. The selection must
/// be one [`crate::engine::check_selection`] accepts as it stands.
pub(crate) fn parse_state(text: &[u8], metainfo: Metainfo) -> Option<Saved> {
    let text = std::str::from_utf8(text).ok()?;
    let mut lines = text.lines();
    let v1 = match lines.next()? {
        STATE_HEADER => false,
        STATE_HEADER_V1 => true,
        _ => return None,
    };
    let selected: Vec<usize> = lines
        .next()?
        .strip_prefix("selected")?
        .split_ascii_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let paused = match lines.next()? {
        "paused 0" => false,
        "paused 1" => true,
        _ => return None,
    };
    let (uploaded, seeding, limits, finished) = if v1 {
        (0, Duration::ZERO, None, None)
    } else {
        let uploaded = lines.next()?.strip_prefix("uploaded ")?.parse().ok()?;
        let seeding = lines.next()?.strip_prefix("seeding ")?.parse().ok()?;
        let limits = parse_limits(lines.next()?.strip_prefix("limits ")?).ok()?;
        let finished = parse_finished(lines.next()?.strip_prefix("finished ")?).ok()?;
        (uploaded, Duration::from_secs(seeding), limits, finished)
    };
    if lines.next().is_some() {
        return None;
    }
    let checked = crate::engine::check_selection(&metainfo, &selected).ok()?;
    if checked != selected {
        return None;
    }
    Some(Saved {
        metainfo,
        selected,
        paused,
        uploaded,
        seeding,
        limits,
        finished,
    })
}

/// `default`, or `<ratio in hundredths or -> <seconds or ->`.
fn limits_text(limits: Option<SeedLimits>) -> String {
    match limits {
        None => "default".to_owned(),
        Some(l) => format!(
            "{} {}",
            l.ratio
                .map_or_else(|| "-".to_owned(), |r| r.hundredths().to_string()),
            l.time
                .map_or_else(|| "-".to_owned(), |t| t.as_secs().to_string()),
        ),
    }
}

/// `None` for `default`; an error when unreadable.
fn parse_limits(text: &str) -> Result<Option<SeedLimits>, ()> {
    if text == "default" {
        return Ok(None);
    }
    let (ratio, time) = text.split_once(' ').ok_or(())?;
    let ratio = match ratio {
        "-" => None,
        n => Some(Ratio::from_hundredths(n.parse().map_err(drop)?)),
    };
    let time = match time {
        "-" => None,
        n => Some(Duration::from_secs(n.parse().map_err(drop)?)),
    };
    Ok(Some(SeedLimits { ratio, time }))
}

fn finished_text(finished: Option<SeedEnd>) -> &'static str {
    match finished {
        None => "no",
        Some(SeedEnd::Ratio) => "ratio",
        Some(SeedEnd::Time) => "time",
        Some(SeedEnd::Stopped) => "stopped",
    }
}

/// `None` for `no`; an error when unreadable.
fn parse_finished(text: &str) -> Result<Option<SeedEnd>, ()> {
    Ok(match text {
        "no" => None,
        "ratio" => Some(SeedEnd::Ratio),
        "time" => Some(SeedEnd::Time),
        "stopped" => Some(SeedEnd::Stopped),
        _ => return Err(()),
    })
}

/// The folder must be a real folder, ours, with no access for group or
/// others.
fn check_private_dir(path: &Path) -> Result<(), EngineError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| EngineError::Io("open the engine folder", e.kind()))?;
    if !meta.file_type().is_dir() {
        return Err(EngineError::UnsafeRoot("not a folder, or a symbolic link"));
    }
    let access = platform::fs::access(path, &meta)
        .map_err(|e| EngineError::Io("open the engine folder", e.kind()))?;
    if !access.owned_by_me {
        return Err(EngineError::UnsafeRoot("owned by another user"));
    }
    if access.open_to_others {
        return Err(EngineError::UnsafeRoot("open to other users"));
    }
    Ok(())
}

fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut out = Vec::new();
    file.take(cap + 1).read_to_end(&mut out).ok()?;
    if out.len() as u64 > cap {
        return None;
    }
    Some(out)
}

fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let io = |e: io::Error| EngineError::Io("save the download's state", e.kind());
    let mut temp_name = target.as_os_str().to_owned();
    temp_name.push(".tmp");
    let temp = PathBuf::from(temp_name);
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&temp, target).map_err(io)?;
    platform::fs::sync_dir(dir).map_err(io)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    /// Whether `path` is ours and closed to others, as the roots' checks
    /// read it.
    fn private(path: &Path) -> bool {
        let access =
            platform::fs::access(path, &fs::symlink_metadata(path).expect("stat")).expect("access");
        access.owned_by_me && !access.open_to_others
    }

    #[cfg(unix)]
    #[test]
    fn an_open_root_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().join("engine");
        fs::create_dir(&root).expect("mkdir");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            Root::open(&root).map(|_| ()),
            Err(EngineError::UnsafeRoot("open to other users"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_root_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let real = temp.path().join("real");
        DirBuilder::new().mode(0o700).create(&real).expect("mkdir");
        let link = temp.path().join("engine");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert_eq!(
            Root::open(&link).map(|_| ()),
            Err(EngineError::UnsafeRoot("not a folder, or a symbolic link"))
        );
    }

    #[test]
    fn a_new_root_is_private() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = Root::open(&temp.path().join("downloads/.engine")).expect("root");
        assert!(private(root.path()));
        assert!(private(&root.path().join(STATE_DIR)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let mode = fs::metadata(root.path()).expect("stat").mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Opening it again accepts it.
        Root::open(root.path()).expect("reopen");
    }

    fn metainfo() -> Metainfo {
        let mut bytes = b"d4:infod6:lengthi10e4:name21:Example Manga v01.cbz\
12:piece lengthi16384e6:pieces20:"
            .to_vec();
        bytes.extend_from_slice(&[7; 20]);
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    #[test]
    fn seeding_counts_and_limits_round_trip() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = Root::open(&temp.path().join("engine")).expect("root");
        let hash = metainfo().info_hashes.primary();
        root.create_folder(hash).expect("folder");
        let cases = [
            (None, None),
            (Some(SeedLimits::UNLIMITED), Some(SeedEnd::Stopped)),
            (Some(SeedLimits::DEFAULT), Some(SeedEnd::Ratio)),
            (
                Some(SeedLimits {
                    ratio: None,
                    time: Some(Duration::from_secs(90)),
                }),
                Some(SeedEnd::Time),
            ),
        ];
        for (limits, finished) in cases {
            let saved = Saved {
                uploaded: 12_345,
                seeding: Duration::from_secs(3_600),
                finished,
                ..Saved::new(metainfo(), vec![0], true, limits)
            };
            root.save(&saved).expect("save");
            let loaded = root.load().expect("load");
            assert_eq!(loaded.len(), 1);
            assert_eq!(loaded[0].saved.as_ref(), Some(&saved));
        }
    }

    /// A hybrid torrent with a file larger than a piece: its `piece
    /// layers` are not part of what [`Metainfo::to_torrent`] saves.
    fn hybrid_metainfo() -> Metainfo {
        let leaf = |len: &str, root: u8| {
            let mut out = format!("d0:d6:lengthi{len}e11:pieces root32:").into_bytes();
            out.extend_from_slice(&[root; 32]);
            out.extend_from_slice(b"ee");
            out
        };
        let mut info = b"d9:file treed5:a.cbz".to_vec();
        info.extend(leaf("49152", 1));
        info.extend_from_slice(b"5:b.cbz");
        info.extend(leaf("20", 2));
        info.extend_from_slice(
            b"e5:filesld6:lengthi49152e4:pathl5:a.cbzeed6:lengthi20e4:pathl5:b.cbzeee\
12:meta versioni2e4:name13:Example Manga12:piece lengthi16384e6:pieces80:",
        );
        info.extend_from_slice(&[7; 80]);
        info.push(b'e');
        let mut bytes = b"d4:info".to_vec();
        bytes.extend(info);
        bytes.extend_from_slice(b"12:piece layersd32:");
        bytes.extend_from_slice(&[1; 32]);
        bytes.extend_from_slice(b"96:");
        bytes.extend_from_slice(&[0; 96]);
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    #[test]
    fn a_torrent_saved_without_its_piece_layers_reads_back() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = Root::open(&temp.path().join("engine")).expect("root");
        let saved = Saved::new(hybrid_metainfo(), vec![0, 1], false, None);
        root.create_folder(saved.metainfo.info_hashes.primary())
            .expect("folder");
        root.save(&saved).expect("save");
        assert_eq!(root.load().expect("load")[0].saved.as_ref(), Some(&saved));
    }

    #[test]
    fn a_first_version_state_reads_with_zero_counts() {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = Root::open(&temp.path().join("engine")).expect("root");
        let saved = Saved::new(metainfo(), vec![0], false, None);
        root.save(&saved).expect("save");
        let hash = saved.metainfo.info_hashes.primary();
        let file = root.state_dir().join(format!("{hash}.state"));
        fs::write(&file, format!("{STATE_HEADER_V1}\nselected 0\npaused 0\n")).expect("write");
        assert_eq!(root.load().expect("load")[0].saved.as_ref(), Some(&saved));
        // Anything else odd is unreadable, not guessed at.
        let newer = STATE_HEADER.replace(" 2", " 3");
        for bad in [
            format!("{STATE_HEADER}\nselected 0\npaused 0\n"),
            format!(
                "{STATE_HEADER}\nselected 0\npaused 0\nuploaded x\nseeding 0\nlimits default\nfinished no\n"
            ),
            format!(
                "{STATE_HEADER}\nselected 0\npaused 0\nuploaded 0\nseeding 0\nlimits 1\nfinished no\n"
            ),
            format!(
                "{STATE_HEADER}\nselected 0\npaused 0\nuploaded 0\nseeding 0\nlimits default\nfinished maybe\n"
            ),
            format!("{newer}\nselected 0\npaused 0\n"),
        ] {
            fs::write(&file, &bad).expect("write");
            assert_eq!(root.load().expect("load")[0].saved, None, "{bad:?}");
        }
    }

    #[cfg(unix)]
    fn roots(base: &Path, manga: &str, anime: Option<&str>, cache: Option<&str>) -> Roots {
        Roots {
            manga: Some(base.join(manga)),
            anime: anime.map(|a| base.join(a)),
            cache: cache.map(|c| base.join(c)),
        }
    }

    #[cfg(unix)]
    #[test]
    fn overlapping_roots_are_refused_before_anything_is_made() {
        use std::os::unix::fs::MetadataExt as _;
        let temp = tempfile::tempdir().expect("temp dir");
        let base = temp.path();
        let inside = CACHE_IN_LIBRARY;
        let overlap = "two download folders overlap";
        for (roots, why) in [
            // The cache in a library folder, or holding one.
            (
                roots(base, "Manga/.engine", None, Some("Manga/cache")),
                inside,
            ),
            (roots(base, "Manga/.engine", None, Some("Manga")), inside),
            (
                roots(base, "Manga/.engine", None, Some("Manga/.engine/c")),
                inside,
            ),
            (roots(base, "c/Manga/.engine", None, Some("c")), inside),
            (
                roots(
                    base,
                    "Manga/.engine",
                    Some("Anime/.engine"),
                    Some("Anime/x/y"),
                ),
                inside,
            ),
            // One root in another.
            (
                roots(base, "Manga/.engine", Some("Manga/.engine/a"), None),
                overlap,
            ),
            (
                roots(base, "Manga/.engine/a", Some("Manga/.engine"), None),
                overlap,
            ),
        ] {
            assert_eq!(
                RootSet::open(&roots).map(|_| ()),
                Err(EngineError::UnsafeRoot(why)),
                "{roots:?}"
            );
        }
        assert!(
            fs::read_dir(base).expect("read").next().is_none(),
            "nothing was created"
        );
        // A `..` in a part still to be made is not guessed at.
        let odd = Roots::manga(base.join("new/../Manga/.engine"));
        assert!(matches!(
            RootSet::open(&odd),
            Err(EngineError::UnsafeRoot(_))
        ));
        // A link to a library folder is the library folder.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(base.join("Manga"))
            .expect("mkdir");
        std::os::unix::fs::symlink(base.join("Manga"), base.join("link")).expect("link");
        assert_eq!(
            RootSet::open(&roots(base, "Manga/.engine", None, Some("link/c"))).map(|_| ()),
            Err(EngineError::UnsafeRoot(inside))
        );
        // Manga and anime may share one folder; the cache stays apart.
        let shared = roots(
            base,
            "Books/.engine",
            Some("Books/.engine"),
            Some("cache/stream"),
        );
        let set = RootSet::open(&shared).expect("open");
        assert!(set.same(RootKind::Manga, RootKind::Anime));
        assert!(!set.same(RootKind::Manga, RootKind::Cache));
        assert_eq!(set.each().len(), 2);
        let mode = fs::metadata(base.join("cache/stream"))
            .expect("stat")
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(
            set.get(RootKind::Cache).expect("cache").path(),
            fs::canonicalize(base.join("cache/stream")).expect("canonical")
        );
        // No root at all is not an engine.
        assert_eq!(
            RootSet::open(&Roots::default()).map(|_| ()),
            Err(EngineError::Settings("no download folder"))
        );
        let only_manga = RootSet::open(&roots(base, "Books/.engine", None, None)).expect("open");
        assert_eq!(
            only_manga.get(RootKind::Cache).map(|_| ()),
            Err(EngineError::NoRoot(RootKind::Cache))
        );
    }

    fn anime_and_cache(base: &Path) -> Roots {
        Roots {
            anime: Some(base.join("Anime/.engine")),
            cache: Some(base.join("cache")),
            ..Roots::default()
        }
    }

    /// A cache and a library root with one torrent in the cache, its
    /// folder holding a nested file.
    fn cached(base: &Path) -> (RootSet, Saved) {
        let set = RootSet::open(&anime_and_cache(base)).expect("open");
        let saved = Saved::new(metainfo(), vec![0], false, None);
        let cache = set.get(RootKind::Cache).expect("cache");
        let hash = saved.metainfo.info_hashes.primary();
        let folder = cache.create_folder(hash).expect("folder");
        fs::write(folder.join("Example Manga v01.cbz"), b"0123456789").expect("write");
        fs::create_dir(folder.join("extras")).expect("mkdir");
        fs::write(
            folder.join("extras/notes.txt"),
            vec![7u8; 3 * COPY_CHUNK + 5],
        )
        .expect("write");
        cache.save(&saved).expect("save");
        (set, saved)
    }

    /// Where the torrent is: the one root holding its state, which must
    /// also hold its whole folder, and nothing of it left anywhere else.
    fn whole_in(set: &RootSet, saved: &Saved) -> RootKind {
        let hash = saved.metainfo.info_hashes.primary();
        let mut found = Vec::new();
        for (kind, root) in set.distinct() {
            assert!(!root.part_folder(hash).exists(), "a copy left in {kind}");
            assert_eq!(root.read_move(hash), None, "a journal left in {kind}");
            if root.has_state(hash) {
                assert_eq!(root.read_saved(hash).as_ref(), Some(saved));
                let folder = root.verify_folder(hash).expect("folder");
                assert_eq!(
                    fs::read(folder.join("Example Manga v01.cbz")).expect("read"),
                    b"0123456789"
                );
                assert_eq!(
                    fs::read(folder.join("extras/notes.txt")).expect("read"),
                    vec![7u8; 3 * COPY_CHUNK + 5]
                );
                found.push(kind);
            } else {
                assert!(!root.folder(hash).exists(), "a folder left in {kind}");
            }
        }
        assert_eq!(found.len(), 1, "{found:?}");
        found[0]
    }

    #[test]
    fn a_move_renames_or_copies_and_verifies() {
        for transfer in [Transfer::Auto, Transfer::Copy] {
            let temp = tempfile::tempdir().expect("temp dir");
            let (set, saved) = cached(temp.path());
            let (cache, anime) = (
                set.get(RootKind::Cache).expect("cache"),
                set.get(RootKind::Anime).expect("anime"),
            );
            relocate(cache, anime, RootKind::Anime, &saved, transfer).expect("moved");
            assert_eq!(whole_in(&set, &saved), RootKind::Anime, "{transfer:?}");
            let hash = saved.metainfo.info_hashes.primary();
            // A copy is closed to others, folders and files alike.
            if transfer == Transfer::Copy {
                let folder = anime.folder(hash);
                for path in [
                    folder.clone(),
                    folder.join("extras"),
                    folder.join("extras/notes.txt"),
                ] {
                    assert!(private(&path), "{path:?}");
                }
            }
            // Moving it again where it is refuses to overwrite.
            assert!(matches!(
                relocate(anime, anime, RootKind::Anime, &saved, transfer),
                Err(Moved {
                    error: EngineError::FolderExists,
                    committed: false
                })
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_cannot_finish_leaves_the_torrent_where_it_was() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let (cache, anime) = (
            set.get(RootKind::Cache).expect("cache"),
            set.get(RootKind::Anime).expect("anime"),
        );
        let hash = saved.metainfo.info_hashes.primary();
        // A link inside is refused, never followed.
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, b"not ours").expect("write");
        std::os::unix::fs::symlink(&outside, cache.folder(hash).join("extras/link")).expect("link");
        let failed =
            relocate(cache, anime, RootKind::Anime, &saved, Transfer::Copy).expect_err("refused");
        assert!(!failed.committed);
        assert!(matches!(failed.error, EngineError::UnsafeRoot(_)));
        fs::remove_file(cache.folder(hash).join("extras/link")).expect("unlink");
        assert_eq!(whole_in(&set, &saved), RootKind::Cache);
        assert_eq!(fs::read(&outside).expect("read"), b"not ours");
        // Something already at its place in the other root is kept.
        DirBuilder::new()
            .mode(0o700)
            .create(anime.folder(hash))
            .expect("mkdir");
        fs::write(anime.folder(hash).join("mine"), b"x").expect("write");
        let failed =
            relocate(cache, anime, RootKind::Anime, &saved, Transfer::Auto).expect_err("refused");
        assert_eq!(failed.error, EngineError::FolderExists);
        assert_eq!(
            fs::read(anime.folder(hash).join("mine")).expect("read"),
            b"x"
        );
        assert_eq!(cache.read_move(hash), None);
    }

    /// An engine stopped after any step of a move finds the torrent in
    /// exactly one root, whole, once its next start settles it: in the
    /// new root from the commit on, in the old one before.
    #[test]
    fn a_move_cut_short_at_any_step_is_settled() {
        for transfer in [Transfer::Auto, Transfer::Copy] {
            for steps in 1..=6 {
                let temp = tempfile::tempdir().expect("temp dir");
                let (set, saved) = cached(temp.path());
                let (cache, anime) = (
                    set.get(RootKind::Cache).expect("cache"),
                    set.get(RootKind::Anime).expect("anime"),
                );
                relocate_until(cache, anime, RootKind::Anime, &saved, transfer, steps)
                    .expect("steps");
                // The next start, on the same folders.
                let again = RootSet::open(&anime_and_cache(temp.path())).expect("reopen");
                assert_eq!(again.recover(), Vec::<InfoHash>::new());
                let committed = match transfer {
                    Transfer::Auto => steps >= 2,
                    Transfer::Copy => steps >= 3,
                };
                let expected = if committed {
                    RootKind::Anime
                } else {
                    RootKind::Cache
                };
                assert_eq!(whole_in(&again, &saved), expected, "{transfer:?} {steps}");
                let loaded = again.load().expect("load");
                assert_eq!(loaded.len(), 1);
                assert_eq!(loaded[0].0, expected);
            }
        }
    }

    /// A copy cut short halfway through a file is deleted; the torrent
    /// stays in the cache. A move to a root the next start lacks waits.
    #[test]
    fn a_half_made_copy_is_dropped_and_a_missing_root_waits() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let (cache, anime) = (
            set.get(RootKind::Cache).expect("cache"),
            set.get(RootKind::Anime).expect("anime"),
        );
        let hash = saved.metainfo.info_hashes.primary();
        cache
            .write_move(hash, RootKind::Anime, anime)
            .expect("journal");
        let part = anime.part_folder(hash);
        DirBuilder::new().mode(0o700).create(&part).expect("mkdir");
        fs::write(part.join("Example Manga v01.cbz"), b"01234").expect("write");
        // Without the anime root, nothing is touched.
        let cache_only = RootSet::open(&Roots {
            cache: Some(temp.path().join("cache")),
            ..Roots::default()
        })
        .expect("open");
        assert_eq!(cache_only.recover(), vec![hash]);
        assert_eq!(
            cache.read_move(hash),
            Some((RootKind::Anime, anime.path().to_owned()))
        );
        assert!(part.exists());
        assert_eq!(set.recover(), Vec::<InfoHash>::new());
        assert_eq!(whole_in(&set, &saved), RootKind::Cache);
        // A journal that does not read back leaves the torrent where it is.
        let older = MOVE_HEADER.replace(" 2", " 1");
        fs::write(cache.move_journal(hash), format!("{older}\nelsewhere\n")).expect("write");
        assert_eq!(set.recover(), Vec::<InfoHash>::new());
        assert_eq!(whole_in(&set, &saved), RootKind::Cache);
    }

    /// A move journalled to one anime folder is not settled against
    /// another: with the anime root set elsewhere since, the committed
    /// folder is neither taken for missing nor touched; the journal waits
    /// for a start whose anime root is the folder it names.
    #[test]
    fn a_move_to_another_folder_than_the_journals_waits() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let (cache, anime) = (
            set.get(RootKind::Cache).expect("cache"),
            set.get(RootKind::Anime).expect("anime"),
        );
        let hash = saved.metainfo.info_hashes.primary();
        // Committed: the folder is in the anime root, nothing saved there.
        relocate_until(cache, anime, RootKind::Anime, &saved, Transfer::Auto, 3).expect("steps");
        assert!(anime.folder(hash).is_dir());
        let elsewhere = RootSet::open(&Roots {
            anime: Some(temp.path().join("Elsewhere/.engine")),
            cache: Some(temp.path().join("cache")),
            ..Roots::default()
        })
        .expect("open");
        assert_eq!(elsewhere.recover(), vec![hash]);
        assert!(cache.read_move(hash).is_some(), "the journal waits");
        assert!(anime.folder(hash).is_dir(), "the moved folder is kept");
        assert!(cache.has_state(hash));
        // Back on the folder it names, the move is finished.
        assert_eq!(set.recover(), Vec::<InfoHash>::new());
        assert_eq!(whole_in(&set, &saved), RootKind::Anime);
    }

    /// A journal reads back only whole: its kind, and a folder in hex of
    /// even length, nothing after.
    #[test]
    fn a_journal_reads_back_only_whole() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let (cache, anime) = (
            set.get(RootKind::Cache).expect("cache"),
            set.get(RootKind::Anime).expect("anime"),
        );
        let hash = saved.metainfo.info_hashes.primary();
        cache
            .write_move(hash, RootKind::Anime, anime)
            .expect("journal");
        let good = fs::read_to_string(cache.move_journal(hash)).expect("read");
        assert_eq!(
            cache.read_move(hash),
            Some((RootKind::Anime, anime.path().to_owned()))
        );
        let hex = good.lines().nth(2).expect("folder").to_owned();
        for bad in [
            format!("{MOVE_HEADER}\nanime\n\n"),
            format!("{MOVE_HEADER}\nanime\n{}\n", &hex[1..]),
            format!("{MOVE_HEADER}\nanime\n{hex}\nmore\n"),
            format!("{MOVE_HEADER}\nanime\n{}zz\n", &hex[2..]),
            format!("{MOVE_HEADER}\nanime\n"),
        ] {
            fs::write(cache.move_journal(hash), &bad).expect("write");
            assert_eq!(cache.read_move(hash), None, "{bad:?}");
        }
    }

    /// A rename the root it goes to refuses leaves the torrent where it
    /// was, the error the file system's.
    #[cfg(unix)]
    #[test]
    fn a_refused_rename_leaves_the_torrent_where_it_was() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let (cache, anime) = (
            set.get(RootKind::Cache).expect("cache"),
            set.get(RootKind::Anime).expect("anime"),
        );
        fs::set_permissions(anime.path(), fs::Permissions::from_mode(0o500)).expect("chmod");
        let failed =
            relocate(cache, anime, RootKind::Anime, &saved, Transfer::Auto).expect_err("refused");
        fs::set_permissions(anime.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        assert!(!failed.committed);
        assert_eq!(
            failed.error,
            EngineError::Io(
                "move the download's folder",
                io::ErrorKind::PermissionDenied
            )
        );
        assert_eq!(whole_in(&set, &saved), RootKind::Cache);
    }

    /// The renames of a move never replace what is at their target, an
    /// empty folder included, which a plain rename would.
    #[test]
    fn a_move_rename_never_replaces_a_folder() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (from, to) = (temp.path().join("from"), temp.path().join("to"));
        fs::create_dir(&from).expect("mkdir");
        fs::write(from.join("file"), b"x").expect("write");
        fs::create_dir(&to).expect("mkdir");
        let err = rename_noreplace(&from, &to).expect_err("refused");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(from.join("file").is_file());
        assert!(to.is_dir());
        fs::remove_dir(&to).expect("rmdir");
        rename_noreplace(&from, &to).expect("renamed");
        assert!(to.join("file").is_file());
    }

    /// A torrent saved in two roots, as a crash between the steps of a
    /// move by hand could leave it, loads once, from the root that holds
    /// its folder, whichever comes first.
    #[test]
    fn a_torrent_saved_twice_loads_from_the_root_with_its_folder() {
        for folder_in in [RootKind::Anime, RootKind::Cache] {
            let temp = tempfile::tempdir().expect("temp dir");
            let set = RootSet::open(&anime_and_cache(temp.path())).expect("open");
            let saved = Saved::new(metainfo(), vec![0], false, None);
            let hash = saved.metainfo.info_hashes.primary();
            for kind in [RootKind::Anime, RootKind::Cache] {
                set.get(kind).expect("root").save(&saved).expect("save");
            }
            set.get(folder_in)
                .expect("root")
                .create_folder(hash)
                .expect("folder");
            let loaded = set.load().expect("load");
            assert_eq!(loaded.len(), 1);
            assert_eq!(loaded[0].0, folder_in);
            assert!(loaded[0].1.folder_ok);
        }
        // Neither has it: the first root's is kept.
        let temp = tempfile::tempdir().expect("temp dir");
        let set = RootSet::open(&anime_and_cache(temp.path())).expect("open");
        let saved = Saved::new(metainfo(), vec![0], false, None);
        for kind in [RootKind::Anime, RootKind::Cache] {
            set.get(kind).expect("root").save(&saved).expect("save");
        }
        let loaded = set.load().expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0, RootKind::Anime);
        assert!(!loaded[0].1.folder_ok);
    }

    #[cfg(unix)]
    #[test]
    fn the_sweep_keeps_only_the_torrents_named() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (set, saved) = cached(temp.path());
        let cache = set.get(RootKind::Cache).expect("cache");
        let hash = saved.metainfo.info_hashes.primary();
        let other = Saved::new(hybrid_metainfo(), vec![0, 1], false, None);
        let other_hash = other.metainfo.info_hashes.primary();
        // Without a state: a folder, a copy, a stray .torrent, odd names.
        cache.create_folder(other_hash).expect("folder");
        fs::write(cache.folder(other_hash).join("a.cbz"), b"a").expect("write");
        DirBuilder::new()
            .mode(0o700)
            .create(cache.part_folder(other_hash))
            .expect("mkdir");
        fs::write(cache.path().join("stray.mkv"), b"x").expect("write");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).expect("mkdir");
        fs::write(outside.join("keep"), b"k").expect("write");
        std::os::unix::fs::symlink(&outside, cache.path().join("link")).expect("link");
        fs::write(
            cache.state_dir().join(format!("{other_hash}.torrent")),
            b"d4:infodee",
        )
        .expect("write");
        fs::write(cache.state_dir().join("x.state.tmp"), b"").expect("write");
        let keep: BTreeSet<InfoHash> = [hash].into();
        assert_eq!(cache.sweep(&keep), 6);
        assert_eq!(whole_in(&set, &saved), RootKind::Cache);
        let left: Vec<_> = fs::read_dir(cache.path())
            .expect("read")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(fs::read(outside.join("keep")).expect("read"), b"k");
        assert_eq!(cache.sweep(&keep), 0);
    }

    /// The tags in files written before the rename (ADR 0036): changing
    /// one makes every existing file unreadable.
    /// A journal names its folder by its UTF-16 units on Windows, so a
    /// name that is not valid Unicode reads back as it was.
    #[cfg(windows)]
    #[test]
    fn a_journal_keeps_a_name_that_is_not_unicode() {
        use std::os::windows::ffi::OsStringExt as _;
        let odd = PathBuf::from(std::ffi::OsString::from_wide(&[
            u16::from(b'C'),
            u16::from(b':'),
            u16::from(b'\\'),
            0xd800,
            u16::from(b'x'),
        ]));
        assert!(odd.to_str().is_none());
        assert_eq!(path_from_hex(&path_hex(&odd)), Some(odd));
        assert_eq!(path_from_hex("004"), None);
        assert_eq!(path_from_hex("00zz"), None);
    }

    #[test]
    fn the_format_tags_keep_the_former_name() {
        assert_eq!(STATE_HEADER, "teno-engine-state 2"); // Format tag: keeps the former name (ADR 0036).
        assert_eq!(STATE_HEADER_V1, "teno-engine-state 1"); // Format tag: keeps the former name (ADR 0036).
        assert_eq!(MOVE_HEADER, "teno-engine-move 2"); // Format tag: keeps the former name (ADR 0036).
    }
}
