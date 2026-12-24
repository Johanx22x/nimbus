// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Archives the reader cannot open (RAR, 7z, tar) repacked as a CBZ of
//! their pages, outside the app process (ADR 0028).
//!
//! Nimbus has no decoder of its own for these formats. When the system has
//! `bsdtar` (libarchive, BSD-2-Clause), it is run as a separate process
//! that turns the archive into a tar stream on its standard output
//! (`bsdtar -c -f - --format pax @archive`); Nimbus reads that stream
//! itself, keeps only the entries that are page images by their bytes,
//! and writes the CBZ itself. `bsdtar` never writes a file, never sees a
//! name Nimbus chose, and its own path handling is never used: entry names
//! are only sorted, never turned into paths.
//!
//! - **The tool** ([`Tool`]) is looked up once, in fixed system folders,
//!   and refused when it, or a folder above it, can be written by anyone
//!   but its owner (root or the user). With no usable `bsdtar` these
//!   formats stay unreadable, and the UI says it needs `bsdtar`.
//! - **The process** gets an argument list (no shell), an empty
//!   environment but for a UTF-8 locale, no standard input, and its
//!   errors dropped. Under bubblewrap, when the system has it and it
//!   works, it also runs with no network, no home and only the archive
//!   itself and the system's `/usr` visible, read only. Each run has a
//!   deadline ([`Limits::timeout`]) and is killed at it, on a cancel, or
//!   when the app quits ([`shutdown`]).
//! - **The stream** is read with Nimbus's own bounds ([`Limits`]): entries,
//!   name length, bytes per entry and in all. Anything over a bound
//!   refuses the whole archive.
//! - **Two runs.** The first reads the stream to learn the pages and
//!   their order (the reader's natural order by name); the second writes
//!   them, in the archive's order, under names that sort into that order
//!   (`001.jpg`, `002.png`, …). Both runs must see the same entries.
//!   The CBZ is stored, not compressed, with fixed times, so the same
//!   archive always gives the same bytes: that is how a copy a crash
//!   left behind is recognised as ours (ADR 0020).
//!
//! Every call blocks on a child process: run it off the UI thread.

mod tar;
// Shell-script stand-ins for `bsdtar`, and Unix modes: Unix only.
#[cfg(all(test, unix))]
pub(crate) mod tests;
mod tool;

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use domain::library::ContentHash;
use reader::BookLimits;
use sha2::{Digest, Sha256};
use zip::write::{SimpleFileOptions, ZipWriter};
use zip::{CompressionMethod, DateTime};

pub use tool::{Tool, ToolError};

/// Extensions of the archives repacked, in lowercase. A file with one of
/// them that is really a ZIP is read as the ZIP it is.
pub const EXTENSIONS: &[&str] = &["cbr", "rar", "cb7", "7z", "cbt", "tar"];

/// Whether `ext` (lowercase) is one of [`EXTENSIONS`].
#[must_use]
pub fn repackable_extension(ext: &str) -> bool {
    EXTENSIONS.contains(&ext)
}

/// What a file holds, by its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A ZIP archive (a CBZ, or an EPUB), which the reader opens.
    Zip,
    /// A RAR archive, version 4 or 5.
    Rar,
    /// A 7z archive.
    SevenZip,
    /// A tar archive (ustar or pax).
    Tar,
    /// Anything else.
    Other,
}

impl Format {
    /// Whether it is repacked rather than read as it is.
    #[must_use]
    pub fn repacked(self) -> bool {
        matches!(self, Self::Rar | Self::SevenZip | Self::Tar)
    }
}

/// Bytes [`sniff`] needs to tell every [`Format`] apart.
pub const SNIFF_BYTES: usize = 512;

/// The format of the file whose first bytes are `head` (up to
/// [`SNIFF_BYTES`] of them).
#[must_use]
pub fn sniff_bytes(head: &[u8]) -> Format {
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        Format::Zip
    } else if head.starts_with(b"Rar!\x1a\x07\x00") || head.starts_with(b"Rar!\x1a\x07\x01\x00") {
        Format::Rar
    } else if head.starts_with(b"7z\xbc\xaf\x27\x1c") {
        Format::SevenZip
    } else if head.get(257..262) == Some(b"ustar".as_slice()) {
        Format::Tar
    } else {
        Format::Other
    }
}

/// The format of the regular file at `path`, read without following a
/// link.
///
/// # Errors
///
/// It cannot be opened or read, or it is not a regular file.
pub fn sniff(path: &Path) -> io::Result<Format> {
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    reader::open_file(path)?
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)?;
    Ok(sniff_bytes(&head))
}

/// A page image format the reader decodes, by its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Image {
    /// JPEG.
    Jpeg,
    /// PNG.
    Png,
    /// WebP.
    Webp,
    /// GIF.
    Gif,
}

impl Image {
    /// The image format `head` starts with, if any the reader decodes.
    #[must_use]
    pub fn sniff(head: &[u8]) -> Option<Self> {
        if head.starts_with(&[0xff, 0xd8, 0xff]) {
            Some(Self::Jpeg)
        } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()) {
            Some(Self::Webp)
        } else {
            None
        }
    }

    /// The extension a page of this format gets in the CBZ.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

/// Bytes [`Image::sniff`] needs.
const IMAGE_HEAD: usize = 12;

/// Bounds on one archive and on the process that reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most entries, pages or not.
    pub max_entries: u64,
    /// Longest entry name, in bytes.
    pub max_name: usize,
    /// Most bytes one entry may hold.
    pub max_entry_size: u64,
    /// Most bytes all entries may hold together.
    pub max_total: u64,
    /// How long one run of the tool may take before it is killed.
    pub timeout: Duration,
}

impl Default for Limits {
    /// The reader's own bounds ([`BookLimits`]), names of 4 KiB, and five
    /// minutes a run, which a slow disk reading a large volume twice
    /// stays well within.
    fn default() -> Self {
        let book = BookLimits::default();
        Self {
            max_entries: book.max_entries,
            max_name: 4096,
            max_entry_size: book.max_entry_size,
            max_total: book.max_total_uncompressed,
            timeout: Duration::from_secs(300),
        }
    }
}

/// Why an archive was not repacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepackError {
    /// It holds no page image.
    NoPages,
    /// More entries than [`Limits::max_entries`].
    TooManyEntries,
    /// An entry name longer than [`Limits::max_name`].
    NameTooLong,
    /// An entry larger than [`Limits::max_entry_size`].
    EntryTooLarge,
    /// More bytes in all than [`Limits::max_total`].
    TooLarge,
    /// The tool's output is not a tar stream we read.
    Malformed,
    /// The two runs saw different entries.
    Changed,
    /// The tool did not finish in time, and was killed.
    Timeout,
    /// Cancelled, or the app is quitting.
    Cancelled,
    /// The tool could not read the archive (damaged, encrypted, or a
    /// format it does not know), or could not be started.
    ToolFailed,
    /// Writing the CBZ failed.
    Write(io::ErrorKind),
}

impl std::fmt::Display for RepackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::NoPages => "it holds no page image",
            Self::TooManyEntries => "it holds too many entries",
            Self::NameTooLong => "an entry name is too long",
            Self::EntryTooLarge => "an entry is too large",
            Self::TooLarge => "it is too large in all",
            Self::Malformed => "the archive tool gave output that cannot be read",
            Self::Changed => "the archive changed while it was read",
            Self::Timeout => "the archive tool took too long",
            Self::Cancelled => "cancelled",
            Self::ToolFailed => "the archive tool could not read it",
            Self::Write(kind) => return write!(f, "cannot write the repacked book: {kind}"),
        };
        f.write_str(text)
    }
}

impl std::error::Error for RepackError {}

/// What [`Repacker::repack`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repacked {
    /// Bytes of the CBZ.
    pub size: u64,
    /// Its digest, with the scanner's algorithm (SHA-256 of the bytes).
    pub hash: ContentHash,
    /// Pages in it.
    pub pages: usize,
}

/// How often a [`throttled`] check asks again, at most: a removed
/// download's repack stops within this much after the next entry.
pub const CANCEL_INTERVAL: Duration = Duration::from_millis(100);

/// `check`, asked on the first call and then again only once `interval`
/// has passed since it was last asked; once it says yes, every later
/// call says yes without asking. For a cancel check that costs a
/// database read, given to [`Repacker::repack`], which calls it on every
/// entry.
pub fn throttled(interval: Duration, check: impl Fn() -> bool) -> impl Fn() -> bool {
    let last = std::cell::Cell::new(None::<Instant>);
    let said = std::cell::Cell::new(false);
    move || {
        if said.get() {
            return true;
        }
        let now = Instant::now();
        if last
            .get()
            .is_some_and(|at| now.duration_since(at) < interval)
        {
            return false;
        }
        last.set(Some(now));
        let yes = check();
        said.set(yes);
        yes
    }
}

/// Set once the app quits: every run stops and its tool is killed.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Stops every run, now and later, as when the app quits; each one's
/// tool is killed within a tenth of a second.
pub fn shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

fn shutting_down() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}

/// Repacks archives with one [`Tool`] under one set of [`Limits`].
#[derive(Debug, Clone)]
pub struct Repacker {
    tool: Tool,
    limits: Limits,
}

impl Repacker {
    /// A repacker running `tool` within `limits`.
    #[must_use]
    pub fn new(tool: Tool, limits: Limits) -> Self {
        Self { tool, limits }
    }

    /// The system's: `bsdtar` from the system folders, in bubblewrap when
    /// that works, with the default [`Limits`]. Once found it is kept;
    /// while there is none (`None`), each call looks again, so one
    /// installed meanwhile is found. Blocks on a short check run when it
    /// is found.
    #[must_use]
    pub fn system() -> Option<Arc<Self>> {
        static SYSTEM: Mutex<Option<Arc<Repacker>>> = Mutex::new(None);
        static TOLD: AtomicBool = AtomicBool::new(false);
        let mut found = SYSTEM.lock().unwrap_or_else(PoisonError::into_inner);
        if found.is_none() {
            match Tool::system() {
                Ok(tool) => *found = Some(Arc::new(Self::new(tool, Limits::default()))),
                Err(e) => {
                    if !TOLD.swap(true, Ordering::Relaxed) {
                        tracing::info!("RAR, 7z and tar archives cannot be read: {e}");
                    }
                }
            }
        }
        found.clone()
    }

    /// Whether the system has a usable `bsdtar` ([`Repacker::system`]).
    #[must_use]
    pub fn available() -> bool {
        Self::system().is_some()
    }

    /// Whether the system's repacker ([`Repacker::system`]) runs without
    /// a sandbox, as when bubblewrap is missing or failed its check
    /// (logged at warn level once a session). `false` without one.
    /// Blocks as [`Repacker::system`] does.
    #[must_use]
    pub fn unsandboxed() -> bool {
        Self::system().is_some_and(|r| !r.tool.is_sandboxed())
    }

    /// The tool it runs.
    #[must_use]
    pub fn tool(&self) -> &Tool {
        &self.tool
    }

    /// Repacks the archive at `archive` as a CBZ written to `out`, as the
    /// [module documentation](self) says. `cancel` is asked between
    /// entries; once it says yes, the run stops.
    ///
    /// # Errors
    ///
    /// [`RepackError`]; `out` may then hold part of a CBZ, for the caller
    /// to throw away.
    pub fn repack(
        &self,
        archive: &Path,
        out: impl Write,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Repacked, RepackError> {
        let survey = self.run(archive, cancel, |stream| survey(stream, cancel))?;
        let plan = Plan::new(&survey)?;
        let mut sink = Hashing::new(out);
        let pages = self.run(archive, cancel, |stream| {
            write(stream, &survey, &plan, &mut sink, cancel)
        })?;
        let (size, hash) = sink.finish();
        Ok(Repacked { size, hash, pages })
    }

    /// Runs the tool once on `archive`, giving its stream to `read`; the
    /// tool is killed at the deadline, on a cancel or when `read` stops
    /// early. What `read` returned, once the tool exited cleanly.
    fn run<T>(
        &self,
        archive: &Path,
        cancel: &dyn Fn() -> bool,
        read: impl FnOnce(&mut tar::Stream<'_>) -> Result<T, RepackError>,
    ) -> Result<T, RepackError> {
        if shutting_down() || cancel() {
            return Err(RepackError::Cancelled);
        }
        let mut command = self.tool.command(archive);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| {
            tracing::warn!("cannot start the archive tool: {}", e.kind());
            RepackError::ToolFailed
        })?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(RepackError::ToolFailed);
        };
        let watch = Watchdog::start(&mut child, self.limits.timeout);
        let mut stream = tar::Stream::new(stdout, &self.limits);
        let mut result = read(&mut stream);
        if result.is_ok() && !stream.drain(TRAILER_BYTES) {
            // More after the end than the tool's padding.
            result = Err(RepackError::Malformed);
        }
        drop(stream);
        if result.is_err() {
            // Stopped early: the tool has nothing more to say. Killed
            // before it is waited for, so its id is still its own.
            let _ = child.kill();
        }
        let fired = watch.stop();
        let exited = wait_briefly(&mut child);
        if let Some(reason) = fired {
            return Err(reason);
        }
        let value = result?;
        match exited {
            Some(status) if status.success() => Ok(value),
            _ => Err(RepackError::ToolFailed),
        }
    }
}

/// Most bytes read after the end of the stream: the tool pads its output
/// to a 10 KiB record.
const TRAILER_BYTES: u64 = 64 * 1024;

/// How long a tool whose output has ended may take to exit.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// The child's exit status, once it exits within [`EXIT_GRACE`]; killed
/// and `None` otherwise.
fn wait_briefly(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + EXIT_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                // Not reaped yet, so the id is still the child's.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Kills a child at its deadline or when the app quits, unless stopped
/// first.
struct Watchdog {
    state: Arc<(Mutex<WatchState>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct WatchState {
    stopped: bool,
    fired: Option<RepackError>,
}

/// Kills one child from another thread: by its process id on Unix,
/// through a job object holding it on Windows (which also ends it if the
/// app dies).
#[cfg(unix)]
struct Killer(rustix::process::Pid);

#[cfg(unix)]
impl Killer {
    #[expect(clippy::unnecessary_wraps, reason = "Windows's can fail")]
    fn of(child: &std::process::Child) -> io::Result<Self> {
        Ok(Self(rustix::process::Pid::from_child(child)))
    }

    fn kill(&self) {
        let _ = rustix::process::kill_process(self.0, rustix::process::Signal::KILL);
    }
}

#[cfg(windows)]
struct Killer(winsys::Job);

#[cfg(windows)]
impl Killer {
    fn of(child: &std::process::Child) -> io::Result<Self> {
        let job = winsys::Job::new()?;
        job.assign(child)?;
        Ok(Self(job))
    }

    fn kill(&self) {
        let _ = self.0.terminate(1);
    }
}

impl Watchdog {
    fn start(child: &mut std::process::Child, timeout: Duration) -> Self {
        let killer = match Killer::of(child) {
            Ok(killer) => killer,
            Err(e) => {
                // No watchdog, no run: the child goes now.
                tracing::warn!("cannot watch the archive tool: {e}");
                let _ = child.kill();
                return Self::failed();
            }
        };
        let state = Arc::new((Mutex::new(WatchState::default()), Condvar::new()));
        let shared = Arc::clone(&state);
        let deadline = Instant::now() + timeout;
        let thread = std::thread::Builder::new()
            .name("repack-watch".into())
            .spawn(move || {
                let (lock, wake) = &*shared;
                let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if st.stopped {
                        return;
                    }
                    let now = Instant::now();
                    let reason = if shutting_down() {
                        Some(RepackError::Cancelled)
                    } else if now >= deadline {
                        Some(RepackError::Timeout)
                    } else {
                        None
                    };
                    if let Some(reason) = reason {
                        // The child is not waited for until this thread
                        // is joined, so the id is still the child's.
                        killer.kill();
                        st.fired = Some(reason);
                        return;
                    }
                    let nap = (deadline - now).min(Duration::from_millis(100));
                    st = wake
                        .wait_timeout(st, nap)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            });
        match thread {
            Ok(thread) => Self {
                state,
                thread: Some(thread),
            },
            Err(e) => {
                // No watchdog, no run: the child goes now. (The thread's
                // closure, the killer in it, is gone, so by the child.)
                tracing::warn!("cannot watch the archive tool: {e}");
                let _ = child.kill();
                Self::failed()
            }
        }
    }

    /// A watchdog that could not start: the child was killed.
    fn failed() -> Self {
        let state = Arc::new((Mutex::new(WatchState::default()), Condvar::new()));
        state.0.lock().unwrap_or_else(PoisonError::into_inner).fired =
            Some(RepackError::ToolFailed);
        Self {
            state,
            thread: None,
        }
    }

    /// Stops watching; why it killed the child, if it did.
    fn stop(mut self) -> Option<RepackError> {
        {
            let (lock, wake) = &*self.state;
            lock.lock().unwrap_or_else(PoisonError::into_inner).stopped = true;
            wake.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.state
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fired
    }
}

/// One regular file of the stream, as the first run saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    name: Vec<u8>,
    size: u64,
    /// Its image format, when it is a page.
    page: Option<Image>,
}

/// Reads the whole stream, learning its regular files and which are
/// pages.
fn survey(
    stream: &mut tar::Stream<'_>,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<Seen>, RepackError> {
    let mut seen = Vec::new();
    while let Some(entry) = stream.next_entry()? {
        if cancel() {
            return Err(RepackError::Cancelled);
        }
        if !entry.regular {
            stream.skip_data()?;
            continue;
        }
        let mut head = [0; IMAGE_HEAD];
        let got = stream.read_head(&mut head)?;
        let page = if usable_name(&entry.name) {
            Image::sniff(&head[..got])
        } else {
            None
        };
        stream.skip_data()?;
        seen.push(Seen {
            name: entry.name,
            size: entry.size,
            page,
        });
    }
    Ok(seen)
}

/// Whether a page may be taken from an entry with `name`: not hidden or
/// metadata (as the reader skips them), and nothing that would climb out
/// of a folder if it were a path, which it never is: such an entry is
/// left out rather than ordered among the pages.
fn usable_name(name: &[u8]) -> bool {
    let name = String::from_utf8_lossy(name);
    if name.starts_with('/') || name.starts_with('\\') || name.contains('\0') {
        return false;
    }
    !name
        .split(['/', '\\'])
        .any(|part| part == ".." || (part.starts_with('.') && part != ".") || part == "__MACOSX")
}

/// Where each page of a survey goes in the CBZ.
struct Plan {
    /// By the survey's index: the page's position in reading order.
    rank: Vec<Option<usize>>,
    pages: usize,
    width: usize,
}

impl Plan {
    fn new(seen: &[Seen]) -> Result<Self, RepackError> {
        let mut order: Vec<usize> = (0..seen.len())
            .filter(|&i| seen[i].page.is_some())
            .collect();
        if order.is_empty() {
            return Err(RepackError::NoPages);
        }
        let names: Vec<String> = seen
            .iter()
            .map(|s| String::from_utf8_lossy(&s.name).into_owned())
            .collect();
        // Stable: two pages of one name keep the archive's order.
        order.sort_by(|&a, &b| reader::natural_cmp(&names[a], &names[b]));
        let mut rank = vec![None; seen.len()];
        for (r, &i) in order.iter().enumerate() {
            rank[i] = Some(r);
        }
        let pages = order.len();
        Ok(Self {
            rank,
            pages,
            width: pages.to_string().len().max(3),
        })
    }
}

/// Reads the stream again and writes its pages as a CBZ to `out`.
fn write<W: Write>(
    stream: &mut tar::Stream<'_>,
    seen: &[Seen],
    plan: &Plan,
    out: &mut Hashing<W>,
    cancel: &dyn Fn() -> bool,
) -> Result<usize, RepackError> {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    let mut zip = ZipWriter::new_stream(&mut *out);
    let write_error = |e: zip::result::ZipError| match e {
        zip::result::ZipError::Io(e) => RepackError::Write(e.kind()),
        _ => RepackError::Write(io::ErrorKind::Other),
    };
    let mut index = 0;
    let mut written = 0;
    while let Some(entry) = stream.next_entry()? {
        if cancel() {
            return Err(RepackError::Cancelled);
        }
        if !entry.regular {
            stream.skip_data()?;
            continue;
        }
        let Some(before) = seen.get(index) else {
            return Err(RepackError::Changed);
        };
        if before.name != entry.name || before.size != entry.size {
            return Err(RepackError::Changed);
        }
        let rank = plan.rank[index];
        index += 1;
        let (Some(rank), Some(image)) = (rank, before.page) else {
            stream.skip_data()?;
            continue;
        };
        let mut head = [0; IMAGE_HEAD];
        let got = stream.read_head(&mut head)?;
        if Image::sniff(&head[..got]) != Some(image) {
            return Err(RepackError::Changed);
        }
        let name = format!(
            "{:0width$}.{}",
            rank + 1,
            image.extension(),
            width = plan.width
        );
        zip.start_file(name, options).map_err(write_error)?;
        zip.write_all(&head[..got])
            .map_err(|e| RepackError::Write(e.kind()))?;
        let copied = stream.copy_data(&mut zip)?;
        if copied.saturating_add(got as u64) != entry.size {
            return Err(RepackError::Malformed);
        }
        written += 1;
    }
    if index != seen.len() || written != plan.pages {
        return Err(RepackError::Changed);
    }
    zip.finish().map_err(write_error)?;
    Ok(written)
}

/// Writes through to `inner`, hashing and counting what goes by.
struct Hashing<W> {
    inner: W,
    hasher: Sha256,
    size: u64,
}

impl<W: Write> Hashing<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            size: 0,
        }
    }

    fn finish(self) -> (u64, ContentHash) {
        (
            self.size,
            ContentHash::from_bytes(self.hasher.finalize().into()),
        )
    }
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The tool's arguments for `archive`, inside or outside the sandbox:
/// write a pax stream of its entries to the standard output.
fn tool_args(archive: &Path) -> Vec<OsString> {
    let mut source = OsString::from("@");
    source.push(archive);
    vec![
        "-c".into(),
        "-f".into(),
        "-".into(),
        "--format".into(),
        "pax".into(),
        source,
    ]
}

/// How a command is started: a test can see it without running it.
fn prepare(command: &mut Command) {
    command.env_clear().env("LC_ALL", "C.UTF-8");
    #[cfg(unix)]
    command.current_dir("/");
    // Windows programs need the system folder's name to start.
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", &root).current_dir(root);
    }
}
