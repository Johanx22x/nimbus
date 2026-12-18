// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library scanner: walks one library folder and describes what it
//! holds as a [`ScannedLibrary`], for [`storage::Store::upsert_library`].
//!
//! Layout it understands:
//!
//! - Each folder directly inside the library folder is a **series**. Its
//!   readable items are archives (`.cbz`, `.zip`, `.epub`) and folders of
//!   images; each item is one chapter (or one volume, when only a volume
//!   number is found).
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

/// Archive extensions read as chapters, in lowercase.
const ARCHIVES: &[&str] = &["cbz", "zip", "epub"];
/// Image extensions that make a folder a chapter, in lowercase.
const IMAGES: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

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
fn entries(dir: &Path) -> io::Result<Vec<(String, PathBuf, fs::Metadata)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if hidden(&name) {
            continue;
        }
        // `DirEntry::metadata` does not follow links.
        let meta = entry.metadata()?;
        if meta.file_type().is_symlink() {
            continue;
        }
        out.push((name, entry.path(), meta));
    }
    out.sort_by(|a, b| reader::natural_cmp(&a.0, &b.0));
    Ok(out)
}

fn is_archive(path: &Path) -> bool {
    extension(path).is_some_and(|e| ARCHIVES.contains(&e.as_str()))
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

/// SHA-256 of a file's content.
fn hash_file(path: &Path) -> io::Result<ContentHash> {
    let mut file = fs::File::open(path)?;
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

fn number(p: &manga::Parsed) -> Number {
    let n = p.range.start;
    Number::from_thousandths(n.whole.saturating_mul(1000) + u32::from(n.thousandths))
}

/// Volume and chapter numbers of a parsed name. A number with no unit,
/// left so by the group, is taken as a chapter.
fn numbers(name: &MangaName) -> (Option<Number>, Option<Number>) {
    let volume = name.volume.as_ref().map(number);
    let chapter = name.chapter.as_ref().or(name.unmarked.as_ref()).map(number);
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
        _ => hash_file(&item.path)?,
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
    let mut works = Vec::new();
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
            let chapters = chapters(root, &name, &found, known, &mut skipped);
            if !chapters.is_empty() {
                works.push(ScannedWork {
                    path: PathBuf::from(&name),
                    title: series_title(&name),
                    kind: MediaKind::Manga,
                    chapters,
                });
            }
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
        let chapters = chapters(root, &title, &found, known, &mut skipped);
        if !chapters.is_empty() {
            works.push(ScannedWork {
                path: PathBuf::from(&title),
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
        write(&root.join("cover.pdf"), b"loose, not an archive");
        write(&root.join(".hidden/Secret v01.cbz"), b"hidden on purpose");
        write(&root.join("Lantern Atlas/.cache"), b"hidden on purpose");
        let (library, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        assert_eq!(library.works.len(), 1);
        assert_eq!(skipped, 3, "notes.txt, extras/ and cover.pdf");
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
}
