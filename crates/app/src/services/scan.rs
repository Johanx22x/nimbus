// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library scanner: walks one library folder and describes what it
//! holds as a [`ScannedLibrary`], for [`storage::Store::upsert_library`].
//!
//! Layout it understands:
//!
//! - Each folder directly inside the library folder is a **series**. Its
//!   readable items are books (`.cbz`, `.zip`, `.epub`, `.pdf`) and
//!   folders of images; each item is one chapter (or one volume, when only a volume
//!   number is found). A file named as a RAR, 7z or tar archive (`.cbr`,
//!   `.rar`, …) that is really a ZIP is an archive too; a real one is
//!   not readable here (placement repacks downloaded ones, ADR 0028).
//! - Archives directly inside the library folder are grouped into series
//!   by the title the parser reads from their names. Such a series has no
//!   folder of its own: its path is the title.
//!
//! Numbers come from [`parser::manga::parse_group`], so siblings decide
//! what an unmarked number is. Symbolic links are never followed, hidden
//! entries are skipped, and the walk stops at [`MAX_ITEMS`].
//!
//! A file's [`ContentHash`] is its SHA-256. Hashing reads the whole file,
//! so a file whose size and modification time match the stored record
//! keeps the stored hash. A folder of images is hashed by its listing
//! (names and sizes), which identifies it without reading every page.
//! Blocking I/O: run it off the UI thread.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use domain::{
    library::{
        ChapterFile, ContentHash, MediaKind, Number, ScannedChapter, ScannedLibrary, ScannedWork,
    },
    time::Timestamp,
};
use parser::manga::{self, MangaName};
use sha2::{Digest, Sha256};

/// Most readable items one scan takes; the rest are left out and logged.
pub const MAX_ITEMS: usize = 50_000;

/// Most entries read from one folder; the rest are left out and logged.
pub const MAX_DIR_ENTRIES: usize = 20_000;

/// Largest file hashed, in bytes; larger ones are skipped and logged.
pub const MAX_FILE_BYTES: u64 = 8 << 30;

/// Book extensions read as chapters, in lowercase: archives and PDFs.
pub(crate) const ARCHIVES: &[&str] = &["cbz", "zip", "epub", "pdf"];
/// Image extensions that make a folder a chapter, in lowercase.
pub(crate) const IMAGES: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// What a previous scan stored for a file: reused when nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    /// Size in bytes.
    pub size: u64,
    /// Modification time.
    pub modified: Timestamp,
    /// The stored digest.
    pub hash: ContentHash,
}

/// Stored digests by path relative to the library folder.
pub type KnownFiles = HashMap<PathBuf, Known>;

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

fn hidden(name: &str) -> bool {
    name.starts_with('.') || name == "__MACOSX"
}

/// A readable item: an archive or a folder of images.
struct Item {
    /// Absolute path.
    path: PathBuf,
    /// The file or folder name.
    name: String,
    folder: bool,
}

/// Entries of `dir` that are not hidden and not links, sorted by name.
/// An entry that cannot be read, or whose name is not UTF-8, is skipped
/// and logged; at most [`MAX_DIR_ENTRIES`] are read.
fn entries(dir: &Path) -> io::Result<Vec<(String, PathBuf, fs::Metadata)>> {
    entries_up_to(dir, MAX_DIR_ENTRIES)
}

fn entries_up_to(dir: &Path, cap: usize) -> io::Result<Vec<(String, PathBuf, fs::Metadata)>> {
    let mut out = Vec::new();
    for (seen, entry) in fs::read_dir(dir)?.enumerate() {
        if seen == cap {
            tracing::warn!(
                "{} holds more than {cap} entries; the rest are left out",
                dir.display()
            );
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::warn!("cannot read an entry of {}: {err}", dir.display());
                continue;
            }
        };
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(raw) => {
                tracing::warn!(
                    "skipped {}: its name is not valid UTF-8",
                    dir.join(&raw).display()
                );
                continue;
            }
        };
        if hidden(&name) {
            continue;
        }
        // `DirEntry::metadata` does not follow links.
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", entry.path().display());
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        out.push((name, entry.path(), meta));
    }
    out.sort_by(|a, b| reader::natural_cmp(&a.0, &b.0));
    Ok(out)
}

fn is_archive(path: &Path) -> bool {
    match extension(path) {
        Some(e) if ARCHIVES.contains(&e.as_str()) => true,
        // Told by its bytes: a ZIP under a RAR, 7z or tar name is read as
        // the ZIP it is.
        Some(e) if super::repack::repackable_extension(&e) => {
            super::repack::sniff(path).is_ok_and(|f| f == super::repack::Format::Zip)
        }
        _ => false,
    }
}

/// Whether `dir` directly holds at least one image.
fn holds_images(dir: &Path) -> bool {
    entries(dir).is_ok_and(|list| {
        list.iter().any(|(_, p, m)| {
            m.is_file() && extension(p).is_some_and(|e| IMAGES.contains(&e.as_str()))
        })
    })
}

fn timestamp(meta: &fs::Metadata) -> Timestamp {
    meta.modified()
        .map_or(Timestamp::EPOCH, Timestamp::from_system_time)
}

/// SHA-256 of a file's content. `listed` is what the listing saw: the
/// file opened must still be that regular file (no link, FIFO or device
/// swapped in since), no larger than [`MAX_FILE_BYTES`], and only its
/// listed length is read.
fn hash_file(path: &Path, listed: &fs::Metadata) -> io::Result<ContentHash> {
    hash_file_up_to(path, listed, MAX_FILE_BYTES)
}

fn hash_file_up_to(path: &Path, listed: &fs::Metadata, cap: u64) -> io::Result<ContentHash> {
    let file = reader::open_file(path)?;
    let meta = file.metadata()?;
    if !same_file(&meta, listed) {
        return Err(io::Error::other("the file changed while scanning"));
    }
    if meta.len() > cap {
        return Err(io::Error::other(format!("larger than {cap} bytes")));
    }
    let mut file = file.take(meta.len());
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.len() == b.len()
}

/// A folder chapter: its total size, newest modification time and the
/// digest of its listing.
fn folder_file(dir: &Path) -> io::Result<(u64, Timestamp, ContentHash)> {
    let mut hasher = Sha256::new();
    let (mut size, mut modified) = (0, Timestamp::EPOCH);
    for (name, path, meta) in entries(dir)? {
        if !meta.is_file() || !extension(&path).is_some_and(|e| IMAGES.contains(&e.as_str())) {
            continue;
        }
        size += meta.len();
        modified = modified.max(timestamp(&meta));
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(meta.len().to_le_bytes());
    }
    Ok((
        size,
        modified,
        ContentHash::from_bytes(hasher.finalize().into()),
    ))
}

/// A parsed number, or `None` when it does not fit in thousandths.
fn number(p: &manga::Parsed) -> Option<Number> {
    let n = p.range.start;
    n.whole
        .checked_mul(1000)
        .and_then(|w| w.checked_add(u32::from(n.thousandths)))
        .map(Number::from_thousandths)
}

/// Volume and chapter numbers of a parsed name. A number with no unit,
/// left so by the group, is taken as a chapter.
fn numbers(name: &MangaName) -> (Option<Number>, Option<Number>) {
    let volume = name.volume.as_ref().and_then(number);
    let chapter = name
        .chapter
        .as_ref()
        .or(name.unmarked.as_ref())
        .and_then(number);
    (volume, chapter)
}

/// Scans the items of one series into chapters, in the order found.
fn chapters(
    root: &Path,
    series: &str,
    items: &[Item],
    known: &KnownFiles,
    skipped: &mut usize,
) -> Vec<ScannedChapter> {
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    let parsed = manga::parse_group(series, &names);
    items
        .iter()
        .zip(parsed)
        .filter_map(|(item, name)| {
            let rel = item.path.strip_prefix(root).ok()?.to_owned();
            let file = match chapter_file(item, &rel, known) {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!("cannot read {}: {err}", item.path.display());
                    *skipped += 1;
                    return None;
                }
            };
            let (volume, number) = numbers(&name);
            Some(ScannedChapter {
                volume,
                number,
                title: None,
                file,
            })
        })
        .collect()
}

fn chapter_file(item: &Item, rel: &Path, known: &KnownFiles) -> io::Result<ChapterFile> {
    if item.folder {
        let (size, modified, hash) = folder_file(&item.path)?;
        return Ok(ChapterFile {
            path: rel.to_owned(),
            size,
            modified,
            hash,
        });
    }
    let meta = fs::symlink_metadata(&item.path)?;
    let (size, modified) = (meta.len(), timestamp(&meta));
    let hash = match known.get(rel) {
        Some(k) if k.size == size && k.modified == modified => k.hash,
        _ => hash_file(&item.path, &meta)?,
    };
    Ok(ChapterFile {
        path: rel.to_owned(),
        size,
        modified,
        hash,
    })
}

/// Readable items directly in `dir`. Everything else that is not
/// hidden, and every item past the budget, counts as skipped.
fn items(dir: &Path, budget: &mut usize, skipped: &mut usize) -> io::Result<Vec<Item>> {
    let mut out = Vec::new();
    let list = entries(dir)?;
    let total = list.len();
    for (at, (name, path, meta)) in list.into_iter().enumerate() {
        if *budget == 0 {
            tracing::warn!(
                "{} holds too many items; the rest are left out",
                dir.display()
            );
            *skipped += total - at;
            break;
        }
        let folder = meta.is_dir();
        if (folder && holds_images(&path)) || (meta.is_file() && is_archive(&path)) {
            *budget -= 1;
            out.push(Item { path, name, folder });
        } else {
            *skipped += 1;
        }
    }
    Ok(out)
}

/// The display title of a series folder: what the parser reads, or the
/// folder name.
fn series_title(name: &str) -> String {
    manga::parse_name(name)
        .title
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.to_owned())
}

/// Scans the library folder `root`, which must be absolute. `known`
/// holds the stored digests, so unchanged files are not read again.
///
/// # Errors
///
/// The folder itself cannot be read. Unreadable entries inside it are
/// skipped and logged.
pub fn scan(root: &Path, known: &KnownFiles) -> io::Result<ScannedLibrary> {
    scan_counted(root, known).map(|(library, _)| library)
}

/// [`scan`], and how many entries were skipped: files that are not
/// chapters, folders that hold nothing readable, unreadable items and
/// items past [`MAX_ITEMS`]. Hidden entries and links are not counted:
/// they are left out on purpose.
///
/// # Errors
///
/// As [`scan`].
pub fn scan_counted(root: &Path, known: &KnownFiles) -> io::Result<(ScannedLibrary, usize)> {
    let mut skipped = 0;
    let mut budget = MAX_ITEMS;
    // Series by their path relative to `root`: a folder's name, or the
    // title of loose archives. Loose archives whose title is a series
    // folder's name join that series, so no two works share a path.
    let mut series: BTreeMap<String, (String, Vec<Item>)> = BTreeMap::new();
    let mut loose: BTreeMap<String, (String, Vec<Item>)> = BTreeMap::new();
    for (name, path, meta) in entries(root)? {
        if meta.is_dir() && !holds_images(&path) {
            let found = match items(&path, &mut budget, &mut skipped) {
                Ok(found) => found,
                Err(err) => {
                    tracing::warn!("cannot read {}: {err}", path.display());
                    skipped += 1;
                    continue;
                }
            };
            series.insert(name.clone(), (series_title(&name), found));
        } else if (meta.is_file() && is_archive(&path)) || meta.is_dir() {
            if budget == 0 {
                skipped += 1;
                continue;
            }
            budget -= 1;
            let title = series_title(&name);
            loose
                .entry(title.to_lowercase())
                .or_insert_with(|| (title, Vec::new()))
                .1
                .push(Item {
                    folder: meta.is_dir(),
                    path,
                    name,
                });
        } else {
            skipped += 1;
        }
    }
    for (title, found) in loose.into_values() {
        let (_, items) = series
            .entry(title.clone())
            .or_insert_with(|| (title, Vec::new()));
        items.extend(found);
    }
    let mut works = Vec::new();
    for (path, (title, mut found)) in series {
        found.sort_by(|a, b| reader::natural_cmp(&a.name, &b.name));
        let chapters = chapters(root, &title, &found, known, &mut skipped);
        if !chapters.is_empty() {
            works.push(ScannedWork {
                path: PathBuf::from(path),
                title,
                kind: MediaKind::Manga,
                chapters,
            });
        }
    }
    Ok((
        ScannedLibrary {
            folder: root.to_owned(),
            works,
        },
        skipped,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn series_folders_become_works_with_numbered_chapters() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("Lantern Atlas/Lantern Atlas v01.cbz"), b"one");
        write(&root.join("Lantern Atlas/Lantern Atlas v02.cbz"), b"two");
        write(&root.join("Lantern Atlas/notes.txt"), b"not a chapter");
        write(&root.join("Lantern Atlas/Chapter 3/001.png"), b"page");
        write(&root.join(".hidden/Secret v01.cbz"), b"hidden");
        write(&root.join("Empty Shelf/readme.txt"), b"nothing");

        let scan = scan(root, &KnownFiles::new()).unwrap();
        assert_eq!(scan.works.len(), 1, "{scan:#?}");
        let work = &scan.works[0];
        assert_eq!(work.title, "Lantern Atlas");
        assert_eq!(work.kind, MediaKind::Manga);
        let found: Vec<_> = work
            .chapters
            .iter()
            .map(|c| {
                (
                    c.volume.map(|n| n.to_string()),
                    c.number.map(|n| n.to_string()),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                (None, Some("3".into())),
                (Some("1".into()), None),
                (Some("2".into()), None),
            ]
        );
        assert_eq!(
            work.chapters[1].file.path,
            Path::new("Lantern Atlas/Lantern Atlas v01.cbz")
        );
        assert_ne!(work.chapters[1].file.hash, work.chapters[2].file.hash);
    }

    #[test]
    fn files_that_are_not_chapters_are_counted_as_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("Lantern Atlas/Lantern Atlas v01.cbz"), b"one");
        write(&root.join("Lantern Atlas/notes.txt"), b"not a chapter");
        write(&root.join("Lantern Atlas/extras/readme.txt"), b"no images");
        write(&root.join("cover.psd"), b"loose, not a book");
        write(&root.join(".hidden/Secret v01.cbz"), b"hidden on purpose");
        write(&root.join("Lantern Atlas/.cache"), b"hidden on purpose");
        let (library, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        assert_eq!(library.works.len(), 1);
        assert_eq!(skipped, 3, "notes.txt, extras/ and cover.psd");
    }

    #[test]
    fn pdf_volumes_are_chapters() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("Lantern Atlas/Lantern Atlas v01.pdf"),
            b"one",
        );
        write(&dir.path().join("Salt Road v02.PDF"), b"two");
        let scan = scan(dir.path(), &KnownFiles::new()).unwrap();
        let mut found: Vec<_> = scan
            .works
            .iter()
            .flat_map(|w| w.chapters.iter().map(|c| c.file.path.clone()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                Path::new("Lantern Atlas/Lantern Atlas v01.pdf"),
                Path::new("Salt Road v02.PDF")
            ]
        );
    }

    #[test]
    fn a_zip_under_a_rar_name_is_read_and_a_real_rar_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("Lantern Atlas/Lantern Atlas v01.cbr"),
            b"PK\x03\x04 a zip",
        );
        write(
            &root.join("Lantern Atlas/Lantern Atlas v02.cbr"),
            b"Rar!\x1a\x07\x01\x00",
        );
        write(
            &root.join("Lantern Atlas/Lantern Atlas v03.cb7"),
            b"not an archive",
        );
        let (library, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let chapters: Vec<&Path> = library.works[0]
            .chapters
            .iter()
            .map(|c| c.file.path.as_path())
            .collect();
        assert_eq!(chapters, [Path::new("Lantern Atlas/Lantern Atlas v01.cbr")]);
        assert_eq!(skipped, 2);
    }

    #[test]
    fn loose_archives_are_grouped_by_title() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("Salt Road c001.cbz"), b"a");
        write(&dir.path().join("Salt Road c002.cbz"), b"b");
        write(&dir.path().join("Paper Kite v01.epub"), b"c");
        let scan = scan(dir.path(), &KnownFiles::new()).unwrap();
        let titles: Vec<_> = scan
            .works
            .iter()
            .map(|w| (w.title.as_str(), w.chapters.len()))
            .collect();
        assert_eq!(titles, [("Paper Kite", 1), ("Salt Road", 2)]);
    }

    #[test]
    fn unchanged_files_keep_their_stored_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Atlas/Atlas c01.cbz");
        write(&file, b"content");
        let first = scan(dir.path(), &KnownFiles::new()).unwrap();
        let chapter = &first.works[0].chapters[0].file;
        let stored = ContentHash::from_bytes([9; 32]);
        let known = KnownFiles::from([(
            chapter.path.clone(),
            Known {
                size: chapter.size,
                modified: chapter.modified,
                hash: stored,
            },
        )]);
        let again = scan(dir.path(), &known).unwrap();
        assert_eq!(again.works[0].chapters[0].file.hash, stored);

        // A different size means the file changed: it is read again.
        write(&file, b"new content");
        let changed = scan(dir.path(), &known).unwrap();
        assert_ne!(changed.works[0].chapters[0].file.hash, stored);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("Far v01.cbz"), b"x");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("Far")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("Far v01.cbz"),
            dir.path().join("Far v02.cbz"),
        )
        .unwrap();
        let works = scan(dir.path(), &KnownFiles::new()).unwrap().works;
        assert_eq!(works.len(), 0, "{works:?}");
    }

    #[test]
    fn loose_archives_join_the_series_folder_of_the_same_title() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("Salt Road/Salt Road v01.cbz"), b"one");
        write(&root.join("Salt Road v02.cbz"), b"two");
        let scan = scan(root, &KnownFiles::new()).unwrap();
        assert_eq!(scan.works.len(), 1, "{scan:#?}");
        let work = &scan.works[0];
        assert_eq!(work.path, PathBuf::from("Salt Road"));
        let mut files: Vec<_> = work.chapters.iter().map(|c| c.file.path.clone()).collect();
        files.sort();
        assert_eq!(
            files,
            [
                PathBuf::from("Salt Road/Salt Road v01.cbz"),
                PathBuf::from("Salt Road v02.cbz")
            ]
        );
        // The store takes it: no two works share a path.
        let store = storage::Store::open(root.join("db.sqlite3")).unwrap();
        store
            .upsert_library(scan, Timestamp::from_millis(1))
            .unwrap();
    }

    #[test]
    fn numbers_too_large_for_thousandths_are_no_number() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("Kite/Kite c4294967.5.cbz"), b"x");
        let scan = scan(dir.path(), &KnownFiles::new()).unwrap();
        assert_eq!(scan.works[0].chapters[0].number, None);
    }

    #[test]
    fn hashing_refuses_a_swapped_file_and_files_over_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.cbz");
        let b = dir.path().join("b.cbz");
        write(&a, b"aaaa");
        write(&b, b"bbbb");
        let listed = fs::symlink_metadata(&a).unwrap();
        assert!(hash_file(&a, &listed).is_ok());
        // `b` now sits where `a` was listed.
        fs::rename(&b, &a).unwrap();
        assert!(hash_file(&a, &listed).is_err());
        let listed = fs::symlink_metadata(&a).unwrap();
        assert!(hash_file_up_to(&a, &listed, 3).is_err());
        assert!(hash_file_up_to(&a, &listed, 4).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn hashing_a_fifo_fails_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("x.cbz");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let listed = fs::symlink_metadata(&fifo).unwrap();
        assert!(hash_file(&fifo, &listed).is_err());
    }

    #[test]
    fn a_folder_is_read_up_to_its_entry_cap() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            write(&dir.path().join(format!("{n}.cbz")), b"x");
        }
        assert_eq!(entries_up_to(dir.path(), 3).unwrap().len(), 3);
        assert_eq!(entries_up_to(dir.path(), 10).unwrap().len(), 5);
    }
}
