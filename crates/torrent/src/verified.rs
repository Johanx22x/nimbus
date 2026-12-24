// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The verified-pieces record: what lets a start skip checking every
//! piece on disk again (M3 plan, PR 12).
//!
//! **Why.** librqbit 9.1.0 reads every selected byte back and hashes it
//! each time a torrent is handed to it, three torrents at a time.
//! Measured with `tests/engine_start.rs` (release build, a solid-state
//! disk, 10 torrents of 750 MiB in 1 MiB pieces, 7.3 GiB in all, three
//! runs on a machine already loaded at 12 to 32 on 20 threads,
//! 2026-12-22): every torrent ready 8.4 to 15.5 s after start with a cold
//! page cache, 11.1 to 17.2 s "warm" (7.3 GiB did not stay cached under
//! that load). The cold case is bound by the disk: at the best run's
//! rate, the plan's 15 GB would take 17 s, against its budget of streams
//! usable within 10 s of start. With this record the same start took
//! 0.28 to 1.46 s cold and 0.44 to 0.53 s warm: librqbit still reads back
//! a sample of the claimed pieces.
//!
//! **What.** Once a torrent holds every selected piece (seeding, or
//! paused complete), librqbit writes to its files no more, and it gets
//! `.state/<info hash>.verified` in its root, written off the engine's
//! threads: the pieces librqbit holds, and for every file those pieces
//! touch, its size, device, inode, modification and status-change times,
//! read after the file was synced. Not at shutdown: syncing there took up
//! to 9 s on a busy disk, on the way out. Any later write to a file, by
//! librqbit or anyone, changes its stamp, so a crash or a kill leaves a
//! record that still says only what is true. Every start reads every
//! record and deletes it before librqbit opens a file (librqbit sets each
//! file's length as its check ends, which moves the times anyway); the
//! torrent is recorded again once it is complete in the new run. A
//! torrent still downloading has no record, and is checked in full.
//! When librqbit begins a torrent's check it asks for the bitfield
//! ([`librqbit::VerifiedBitfields`], our patch, `vendor/librqbit`); the
//! record is checked then, against the files as they are at that moment:
//!
//! ```text
//! <HEADER: a format tag that keeps the former name, ADR 0036>
//! hash <info hash>
//! pieces <piece count>
//! bits <the bitfield, hex, most significant bit first>
//! file <index> <length> <dev> <inode> <mtime s> <mtime ns> <ctime s> <ctime ns>
//! ...
//! sha256 <SHA-256 of every line above, newlines included>
//! ```
//!
//! Anything off and the record is dropped and every piece is checked:
//! a different info hash or piece count, a bitfield of the wrong length
//! or with bits past the last piece, a file line missing, repeated, out
//! of order or for a file no claimed piece touches, a file that is not
//! a regular file, is another length, or has another inode or time, a
//! digest that does not match (a truncated or damaged record), more than
//! [`MAX_RECORD_BYTES`]. One changed file drops the whole record, not just
//! its pieces: librqbit takes a bitfield or checks everything.
//!
//! **Trust.** The status-change time cannot be set back from user space:
//! any write to a file, or `touch` restoring its modification time, moves
//! it. So the files are what they were when recorded, short of a write
//! to the raw device, the disk's own corruption, or a write within the
//! same clock tick as the stamp (a few milliseconds; kernels with
//! multigrain timestamps, Linux 6.13 on, give a change right after a
//! stat a finer time). On Windows the stamp is the volume serial
//! number, the file index, the size and the last write and change
//! times, and that is weaker: any process that may write a file's
//! attributes can set its change time back
//! (`SetFileInformationByHandle` with `FILE_BASIC_INFO`), so a write
//! followed by restoring both times goes unseen by the record. What
//! follows still holds there: a record decides nothing the player gets,
//! and librqbit's sample check still reads the files. The digest is no
//! signature: someone who can write the root (ours, 0700, S3 finding 15)
//! can forge a record, as they could the saved metainfo. A record
//! therefore never decides what the player gets: the stream server hashes
//! every piece it serves itself ([`crate::streaming`]), so bytes that
//! changed under a forged record are cut off, never served. Peers check
//! each piece they receive themselves. librqbit also reads back and
//! hashes a sample of the claimed pieces (at least one per file) before
//! it accepts the bitfield, and checks everything when one fails.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use librqbit::dht::Id20;
use sha2::{Digest as _, Sha256};

use crate::metainfo::Metainfo;

/// First line of a record.
const HEADER: &str = "teno-engine-verified 1"; // Format tag: keeps the former name (ADR 0036).

/// Largest record read back: a torrent of 10,000 files and a million
/// pieces fits.
pub(crate) const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;

/// What a file looked like when the record was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    dev: u64,
    ino: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Stamp {
    /// The file at `path`, if it is a regular file, not a link.
    #[cfg(unix)]
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.file_type().is_file().then(|| Self {
            len: meta.size(),
            dev: meta.dev(),
            ino: meta.ino(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// The file at `path`, if it is a regular file, not a link. On
    /// Windows: the volume's serial number for the device, the file index
    /// for the inode, and the last write and change times (`ChangeTime`,
    /// the counterpart of `ctime`), each split into seconds and
    /// nanoseconds of their 100 ns ticks since 1601.
    #[cfg(not(unix))]
    fn of(path: &Path) -> Option<Self> {
        let file = open_attributes(path)?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        let id = platform::fs::identity(&file).ok()?;
        let split = |ticks: i64| {
            (
                ticks.div_euclid(10_000_000),
                ticks.rem_euclid(10_000_000) * 100,
            )
        };
        Some(Self {
            len: id.len,
            dev: id.volume,
            ino: id.index,
            mtime: split(id.last_write),
            ctime: split(id.change),
        })
    }
}

/// Flushes the file at `path` to disk.
#[cfg(unix)]
fn sync_file(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// Flushes the file at `path` to disk. `FlushFileBuffers` needs a
/// handle open for writing on Windows; opening one changes nothing in
/// the file, its times included.
#[cfg(not(unix))]
fn sync_file(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .sync_all()
}

/// Opens `path` for its attributes only, the link itself if it is one,
/// never in the way of the engine's own handles.
#[cfg(not(unix))]
fn open_attributes(path: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()
}

/// The torrent's files that the set bits of `bits` touch, in order, with
/// their paths under `folder`; `None` when the layout does not add up.
/// Padding files are never on disk and are left out.
fn touched(metainfo: &Metainfo, bits: &[u8], folder: &Path) -> Option<Vec<(usize, PathBuf)>> {
    let piece = metainfo.piece_length;
    let has = |p: u64| {
        let byte = usize::try_from(p / 8).ok();
        byte.and_then(|b| bits.get(b))
            .is_some_and(|b| b & (0x80 >> (p % 8)) != 0)
    };
    let mut out = Vec::new();
    let mut offset = 0u64;
    for file in &metainfo.files {
        let start = offset;
        offset = offset.checked_add(file.length)?;
        if file.pad || file.length == 0 {
            continue;
        }
        let (first, last) = (start / piece, (offset - 1) / piece);
        if (first..=last).any(has) {
            out.push((
                file.index,
                folder.join(file.path.iter().collect::<PathBuf>()),
            ));
        }
    }
    Some(out)
}

/// The piece count of `metainfo`, if its layout adds up.
fn piece_count(metainfo: &Metainfo) -> Option<u64> {
    let total = metainfo
        .files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.length))?;
    (metainfo.piece_length > 0).then(|| total.div_ceil(metainfo.piece_length))
}

/// Whether `bits` is the right length for `pieces` with nothing set past
/// the last piece.
fn bits_fit(bits: &[u8], pieces: u64) -> bool {
    let Ok(want) = usize::try_from(pieces.div_ceil(8)) else {
        return false;
    };
    if bits.len() != want {
        return false;
    }
    let spare = (8 - pieces % 8) % 8;
    let mask = u8::try_from((1u16 << spare) - 1).unwrap_or(0xFF);
    bits.last().is_none_or(|last| last & mask == 0)
}

/// Writes the record of `bits` for the torrent in `folder`: every file
/// the set bits touch is synced, then its stamp is taken. `None` when no
/// bit is set, the bitfield does not fit the torrent, a file is not there
/// to stamp, or `stop` is set before a file is synced (the engine is
/// shutting down, and a sync can take seconds on a busy disk).
pub(crate) fn record(
    metainfo: &Metainfo,
    bits: &[u8],
    folder: &Path,
    stop: &AtomicBool,
) -> Option<String> {
    let pieces = piece_count(metainfo)?;
    if !bits_fit(bits, pieces) || bits.iter().all(|&b| b == 0) {
        return None;
    }
    let mut text = format!(
        "{HEADER}\nhash {}\npieces {pieces}\nbits {}\n",
        metainfo.info_hashes.primary(),
        hex(bits)
    );
    for (index, path) in touched(metainfo, bits, folder)? {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        // What is synced cannot be lost to a power cut after the stamp.
        sync_file(&path).ok()?;
        let s = Stamp::of(&path)?;
        let _ = writeln!(
            text,
            "file {index} {} {} {} {} {} {} {}",
            s.len, s.dev, s.ino, s.mtime.0, s.mtime.1, s.ctime.0, s.ctime.1
        );
    }
    let digest = Sha256::digest(text.as_bytes());
    let _ = writeln!(text, "sha256 {}", hex(&digest));
    Some(text)
}

/// The bitfield in `text`, if it is a whole, undamaged record for
/// `metainfo` and every file it names is still as it was then.
pub(crate) fn trusted(text: &[u8], metainfo: &Metainfo, folder: &Path) -> Option<Vec<u8>> {
    if text.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let text = std::str::from_utf8(text).ok()?;
    let body_end = text.rfind("sha256 ")?;
    let (body, tail) = text.split_at(body_end);
    if !body.ends_with('\n') || tail != format!("sha256 {}\n", hex(&Sha256::digest(body))) {
        return None;
    }
    let mut lines = body.lines();
    if lines.next()? != HEADER {
        return None;
    }
    if lines.next()?.strip_prefix("hash ")? != metainfo.info_hashes.primary().to_string() {
        return None;
    }
    let pieces: u64 = lines.next()?.strip_prefix("pieces ")?.parse().ok()?;
    if Some(pieces) != piece_count(metainfo) {
        return None;
    }
    let bits = unhex(lines.next()?.strip_prefix("bits ")?)?;
    if !bits_fit(&bits, pieces) || bits.iter().all(|&b| b == 0) {
        return None;
    }
    let mut wanted = touched(metainfo, &bits, folder)?.into_iter();
    for line in lines {
        let (index, path) = wanted.next()?;
        let mut fields = line.strip_prefix("file ")?.split(' ');
        let mut next = || fields.next()?.parse::<i64>().ok();
        if usize::try_from(next()?).ok()? != index {
            return None;
        }
        let mut unsigned = || u64::try_from(next()?).ok();
        let (len, dev, ino) = (unsigned()?, unsigned()?, unsigned()?);
        let recorded = Stamp {
            len,
            dev,
            ino,
            mtime: (next()?, next()?),
            ctime: (next()?, next()?),
        };
        if next().is_some() {
            return None;
        }
        let length = metainfo.files.get(index)?.length;
        if recorded.len != length || Stamp::of(&path)? != recorded {
            return None;
        }
    }
    // Every file a claimed piece touches must have had its line.
    wanted.next().is_none().then_some(bits)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let digit = |c: u8| match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                _ => None,
            };
            Some(digit(pair[0])? << 4 | digit(pair[1])?)
        })
        .collect()
}

/// A record read at start, waiting for librqbit to ask.
struct Pending {
    text: Vec<u8>,
    metainfo: Metainfo,
    folder: PathBuf,
}

/// The records read at start, handed to librqbit as it begins each
/// torrent's check; each once, so a later start of the same torrent in
/// this run (after a move, say) checks everything.
#[derive(Default)]
pub(crate) struct Records {
    pending: Mutex<HashMap<[u8; 20], Pending>>,
    /// Set when the engine shuts down: records being written give up.
    pub(crate) stop: AtomicBool,
    #[cfg(test)]
    pub(crate) trusted: std::sync::atomic::AtomicUsize,
}

impl Records {
    /// Keeps `text`, the record of the torrent `metainfo` in `folder`.
    pub(crate) fn insert(&self, v1: Id20, text: Vec<u8>, metainfo: Metainfo, folder: PathBuf) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                v1.0,
                Pending {
                    text,
                    metainfo,
                    folder,
                },
            );
    }
}

impl librqbit::VerifiedBitfields for Records {
    fn take(&self, info_hash: Id20) -> Option<Vec<u8>> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&info_hash.0)?;
        let bits = trusted(&pending.text, &pending.metainfo, &pending.folder)?;
        #[cfg(test)]
        self.trusted.fetch_add(1, Ordering::SeqCst);
        Some(bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PIECE: usize = 16 * 1024;

    static KEEP_GOING: AtomicBool = AtomicBool::new(false);

    /// A two-file torrent: the first file ends inside the second's first
    /// piece. Its piece hashes are not looked at here.
    fn metainfo(a: usize, b: usize) -> Metainfo {
        let pieces = (a + b).div_ceil(PIECE);
        let mut bytes = format!(
            "d4:infod5:filesld6:lengthi{a}e4:pathl14:Example 01.assee\
             d6:lengthi{b}e4:pathl14:Example 01.mkveee\
             4:name7:Example12:piece lengthi{PIECE}e6:pieces{}:",
            pieces * 20
        )
        .into_bytes();
        bytes.extend(vec![7u8; pieces * 20]);
        bytes.extend_from_slice(b"ee");
        Metainfo::from_torrent(&bytes).expect("valid")
    }

    struct Setup {
        _temp: tempfile::TempDir,
        folder: PathBuf,
        meta: Metainfo,
    }

    fn setup() -> Setup {
        let temp = tempfile::tempdir().expect("temp");
        let folder = temp.path().join("t");
        fs::create_dir(&folder).expect("mkdir");
        fs::write(folder.join("Example 01.ass"), vec![1u8; 5000]).expect("write");
        fs::write(folder.join("Example 01.mkv"), vec![2u8; 3 * PIECE]).expect("write");
        Setup {
            _temp: temp,
            folder,
            meta: metainfo(5000, 3 * PIECE),
        }
    }

    /// 4 pieces: all set.
    const ALL: [u8; 1] = [0xF0];

    #[test]
    fn a_record_reads_back_while_the_files_are_unchanged() {
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        assert_eq!(text.lines().filter(|l| l.starts_with("file ")).count(), 2);
        assert_eq!(
            trusted(text.as_bytes(), &s.meta, &s.folder),
            Some(ALL.to_vec())
        );
    }

    #[test]
    fn only_the_files_the_set_pieces_touch_are_named() {
        let s = setup();
        // Only the last piece: inside the second file alone.
        let text = record(&s.meta, &[0x10], &s.folder, &KEEP_GOING).expect("record");
        let files: Vec<&str> = text.lines().filter(|l| l.starts_with("file ")).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with("file 1 "));
        assert_eq!(
            trusted(text.as_bytes(), &s.meta, &s.folder),
            Some(vec![0x10])
        );
        // The first file may change: none of the pieces claimed is in it.
        fs::write(s.folder.join("Example 01.ass"), b"changed").expect("write");
        assert!(trusted(text.as_bytes(), &s.meta, &s.folder).is_some());
    }

    /// A file ending right where a piece ends is not touched by the next
    /// piece: only the second file's piece claimed, only it is named.
    #[test]
    fn a_file_ending_on_a_piece_edge_is_not_in_the_next_piece() {
        let s = setup();
        fs::write(s.folder.join("Example 01.ass"), vec![1u8; PIECE]).expect("write");
        let meta = metainfo(PIECE, 3 * PIECE);
        let text = record(&meta, &[0x40], &s.folder, &KEEP_GOING).expect("record");
        let files: Vec<&str> = text.lines().filter(|l| l.starts_with("file ")).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with("file 1 "));
        let text = record(&meta, &[0x80], &s.folder, &KEEP_GOING).expect("record");
        let files: Vec<&str> = text.lines().filter(|l| l.starts_with("file ")).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with("file 0 "));
    }

    /// The largest record the metainfo limits allow (10,000 files, each
    /// with the widest numbers, and a million pieces) is under the cap.
    #[test]
    fn the_largest_record_fits_under_the_cap() {
        let mut text = format!(
            "{HEADER}\nhash {}\npieces 1000000\nbits {}\n",
            "f".repeat(64),
            "ff".repeat(125_000)
        );
        for index in 0..10_000 {
            let _ = writeln!(
                text,
                "file {index} {} {} {} {} {} {} {}",
                256u64 << 30,
                u64::MAX,
                u64::MAX,
                i64::MAX,
                999_999_999,
                i64::MAX,
                999_999_999
            );
        }
        let _ = writeln!(text, "sha256 {}", "0".repeat(64));
        assert!(text.len() as u64 <= MAX_RECORD_BYTES, "{}", text.len());
    }

    /// An empty file first and a padding file (BEP 47) between the two
    /// real ones: neither is on disk, and neither is named.
    #[test]
    fn empty_and_padding_files_are_not_named() {
        let s = setup();
        let pad = PIECE - 5000;
        let pieces = (5000 + pad + 3 * PIECE).div_ceil(PIECE);
        let mut bytes = format!(
            "d4:infod5:filesl\
             d6:lengthi0e4:pathl14:Example 00.txtee\
             d6:lengthi5000e4:pathl14:Example 01.assee\
             d4:attr1:p6:lengthi{pad}e4:pathl4:.pad5:{pad}ee\
             d6:lengthi{}e4:pathl14:Example 01.mkveee\
             4:name7:Example12:piece lengthi{PIECE}e6:pieces{}:",
            3 * PIECE,
            pieces * 20
        )
        .into_bytes();
        bytes.extend(vec![7u8; pieces * 20]);
        bytes.extend_from_slice(b"ee");
        let meta = Metainfo::from_torrent(&bytes).expect("valid");
        assert!(meta.files[2].pad);
        let text = record(&meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        let files: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("file "))
            .map(|l| l.split(' ').next().expect("index"))
            .collect();
        assert_eq!(files, ["1", "3"]);
        assert_eq!(
            trusted(text.as_bytes(), &meta, &s.folder),
            Some(ALL.to_vec())
        );
    }

    #[test]
    fn nothing_to_record() {
        let s = setup();
        assert_eq!(
            record(&s.meta, &[0], &s.folder, &KEEP_GOING),
            None,
            "no piece"
        );
        assert_eq!(
            record(&s.meta, &[0xF0, 0], &s.folder, &KEEP_GOING),
            None,
            "too long"
        );
        assert_eq!(
            record(&s.meta, &[0xF8], &s.folder, &KEEP_GOING),
            None,
            "past the end"
        );
        assert_eq!(
            record(&s.meta, &ALL, &s.folder, &AtomicBool::new(true)),
            None,
            "stopping"
        );
        fs::remove_file(s.folder.join("Example 01.mkv")).expect("rm");
        assert_eq!(
            record(&s.meta, &ALL, &s.folder, &KEEP_GOING),
            None,
            "file gone"
        );
    }

    #[test]
    fn a_changed_file_drops_the_record() {
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        let file = s.folder.join("Example 01.mkv");
        let before = fs::metadata(&file).expect("stat");
        // The same length, its modification time put back: the status
        // change time still moves.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .expect("open");
        #[cfg(unix)]
        std::os::unix::fs::FileExt::write_all_at(&f, &[9], 100).expect("write");
        #[cfg(windows)]
        assert_eq!(
            std::os::windows::fs::FileExt::seek_write(&f, &[9], 100).expect("write"),
            1
        );
        f.set_modified(before.modified().expect("mtime"))
            .expect("touch back");
        drop(f);
        assert_eq!(fs::metadata(&file).expect("stat").len(), before.len());
        assert_eq!(trusted(text.as_bytes(), &s.meta, &s.folder), None);
    }

    #[test]
    fn a_replaced_resized_or_missing_file_drops_the_record() {
        for change in 0..4 {
            let s = setup();
            let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
            let file = s.folder.join("Example 01.ass");
            match change {
                0 => {
                    let other = s.folder.join("other");
                    fs::write(&other, vec![1u8; 5000]).expect("write");
                    fs::rename(&other, &file).expect("replace");
                }
                1 => {
                    let f = fs::OpenOptions::new()
                        .write(true)
                        .open(&file)
                        .expect("open");
                    f.set_len(4000).expect("truncate");
                }
                2 => fs::remove_file(&file).expect("rm"),
                _ => {
                    fs::remove_file(&file).expect("rm");
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(s.folder.join("Example 01.mkv"), &file)
                        .expect("link");
                    #[cfg(windows)]
                    std::os::windows::fs::symlink_file(s.folder.join("Example 01.mkv"), &file)
                        .expect("link");
                }
            }
            assert_eq!(
                trusted(text.as_bytes(), &s.meta, &s.folder),
                None,
                "change {change}"
            );
        }
    }

    #[test]
    fn a_truncated_or_damaged_record_is_not_trusted() {
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        let bytes = text.as_bytes();
        for cut in 0..bytes.len() {
            assert_eq!(
                trusted(&bytes[..cut], &s.meta, &s.folder),
                None,
                "cut {cut}"
            );
        }
        for at in 0..bytes.len() {
            for flip in [0x01, 0x20, 0x80] {
                let mut bad = bytes.to_vec();
                bad[at] ^= flip;
                assert_eq!(trusted(&bad, &s.meta, &s.folder), None, "byte {at}");
            }
        }
        let mut long = bytes.to_vec();
        long.push(b'\n');
        assert_eq!(trusted(&long, &s.meta, &s.folder), None, "extra");
    }

    /// The record with `edit` applied to its body and the digest made
    /// right again, as someone forging it would.
    fn forged(text: &str, edit: impl FnOnce(&mut Vec<String>)) -> Vec<u8> {
        let body = &text[..text.rfind("sha256 ").expect("digest")];
        let mut lines: Vec<String> = body.lines().map(str::to_owned).collect();
        edit(&mut lines);
        let mut body = lines.join("\n");
        body.push('\n');
        let digest = hex(&Sha256::digest(body.as_bytes()));
        format!("{body}sha256 {digest}\n").into_bytes()
    }

    type Edit = Box<dyn Fn(&mut Vec<String>)>;

    #[test]
    fn a_record_that_does_not_fit_the_torrent_is_not_trusted() {
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        assert!(trusted(&forged(&text, |_| {}), &s.meta, &s.folder).is_some());
        let other = metainfo(5001, 3 * PIECE);
        assert_eq!(trusted(text.as_bytes(), &other, &s.folder), None, "hash");
        let edits: Vec<Edit> = vec![
            Box::new(|l| l[0] = HEADER.replace(" 1", " 2")),
            Box::new(|l| l[2] = "pieces 5".into()),
            Box::new(|l| l[3] = "bits f8".into()),
            Box::new(|l| l[3] = "bits f000".into()),
            Box::new(|l| l[3] = "bits 00".into()),
            Box::new(|l| l[3] = "bits F0".into()),
            // The second file's line left out, or the first's twice.
            Box::new(|l| {
                l.remove(5);
            }),
            Box::new(|l| l[5] = l[4].clone()),
            Box::new(|l| l.swap(4, 5)),
            Box::new(|l| l.push(l[5].clone())),
            Box::new(|l| l[4].push_str(" 0")),
            Box::new(|l| l[4] = l[4].replacen("file 0 5000", "file 0 5001", 1)),
            Box::new(|l| l[4] = l[4].replacen("file 0", "file -1", 1)),
            Box::new(|l| l.insert(4, String::new())),
        ];
        for (i, edit) in edits.into_iter().enumerate() {
            assert_eq!(
                trusted(&forged(&text, edit), &s.meta, &s.folder),
                None,
                "edit {i}"
            );
        }
    }

    #[test]
    fn an_oversized_record_is_not_read() {
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        let big = forged(&text, |l| {
            l.push("x".repeat(usize::try_from(MAX_RECORD_BYTES).expect("fits")));
        });
        assert_eq!(trusted(&big, &s.meta, &s.folder), None);
        // Otherwise whole: its first length written with leading zeros,
        // so the record is exactly at the cap, then one byte over.
        let padded = |total: u64| {
            let base = forged(&text, |l| {
                l[4] = l[4].replacen("file 0 ", "file 0 0", 1);
            });
            let zeros = usize::try_from(total).expect("fits") - base.len() + 1;
            forged(&text, |l| {
                l[4] = l[4].replacen("file 0 ", &format!("file 0 {}", "0".repeat(zeros)), 1);
            })
        };
        let at_cap = padded(MAX_RECORD_BYTES);
        assert_eq!(at_cap.len() as u64, MAX_RECORD_BYTES);
        assert_eq!(trusted(&at_cap, &s.meta, &s.folder), Some(ALL.to_vec()));
        let over = padded(MAX_RECORD_BYTES + 1);
        assert_eq!(trusted(&over, &s.meta, &s.folder), None);
    }

    #[test]
    fn each_record_is_handed_over_once() {
        use librqbit::VerifiedBitfields as _;
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING).expect("record");
        let id = match s.meta.info_hashes.v1() {
            Some(domain::download::InfoHash::V1(h)) => Id20::new(h),
            _ => unreachable!("a v1 torrent"),
        };
        let records = Records::default();
        records.insert(id, text.into_bytes(), s.meta.clone(), s.folder.clone());
        assert_eq!(records.take(Id20::new([0; 20])), None, "another torrent");
        assert_eq!(records.take(id), Some(ALL.to_vec()));
        assert_eq!(records.take(id), None, "taken");
    }

    /// Any bytes, or a real record with bytes changed, inserted or cut:
    /// never a panic, and nothing trusted but the record itself.
    #[test]
    fn arbitrary_records_are_not_trusted() {
        use proptest::prelude::*;
        let s = setup();
        let text = record(&s.meta, &ALL, &s.folder, &KEEP_GOING)
            .expect("record")
            .into_bytes();
        let strategy = (
            proptest::collection::vec(any::<u8>(), 0..512),
            0..text.len(),
            any::<bool>(),
        );
        proptest::test_runner::TestRunner::default()
            .run(&strategy, |(noise, at, insert)| {
                prop_assert_eq!(trusted(&noise, &s.meta, &s.folder), None);
                let mut bad = text.clone();
                let end = if insert {
                    at
                } else {
                    (at + noise.len()).min(text.len())
                };
                bad.splice(at..end, noise.iter().copied());
                let got = trusted(&bad, &s.meta, &s.folder);
                prop_assert!(got.is_none() || bad == text);
                Ok(())
            })
            .expect("no record but the real one is trusted");
    }

    #[test]
    fn hex_round_trips() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex(&all)), Some(all));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("AB"), None);
    }

    /// The tags in files written before the rename (ADR 0036): changing
    /// one makes every existing file unreadable.
    #[test]
    fn the_format_tags_keep_the_former_name() {
        assert_eq!(HEADER, "teno-engine-verified 1"); // Format tag: keeps the former name (ADR 0036).
    }
}
