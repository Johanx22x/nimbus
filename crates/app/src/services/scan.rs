// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//! - A folder directly inside the library folder that holds video files,
//!   directly or in the folders inside it, is an **anime** series; each
//!   video is an episode, with its external subtitles and audio as
//!   companions ([`video`]). Its archives and image folders are not read.
//! - Video files directly inside the library folder are grouped into
//!   series by the title [`parser::anime`] reads, as loose archives are.
//!   A loose file whose title names a series of the other kind is
//!   skipped, so no two works share a path.
//!
//! Numbers come from [`parser::manga::parse_group`], so siblings decide
//! what an unmarked number is. Symbolic links are never followed, hidden
//! entries are skipped, and the walk stops at [`MAX_ITEMS`].
//!
//! A readable file's [`ContentHash`] is its SHA-256. Hashing reads the
//! whole file, so a file whose size and modification time match the
//! stored record keeps the stored hash. A folder of images is hashed by
//! its listing (names and sizes), which identifies it without reading
//! every page. A video's is the partial hash of ADR 0025, kept the same
//! way when the stored one was taken under that scheme.
//! Blocking I/O: run it off the UI thread.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use domain::{
    library::{
        ChapterFile, ContentHash, HashScheme, MediaKind, Number, ScannedChapter, ScannedLibrary,
        ScannedWork,
    },
    time::Timestamp,
};
use parser::manga::{self, MangaName};
use sha2::{Digest, Sha256};

pub mod video;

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
    /// How the stored digest was taken: a digest is kept only for a file
    /// hashed again under the same scheme.
    pub scheme: HashScheme,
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
                video: None,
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
        Some(k) if k.size == size && k.modified == modified && k.scheme == HashScheme::Whole => {
            k.hash
        }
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
    // Anime series folders by name, and the loose video files.
    let mut anime: BTreeMap<String, video::Files> = BTreeMap::new();
    let mut loose_videos = video::Files::default();
    for (name, path, meta) in entries(root)? {
        // Videos first: an anime folder often holds its poster too.
        if meta.is_dir() {
            let files = video::walk(root, &path);
            // A file only named as a video does not make a manga
            // series an anime one.
            if video::holds_video(&files) {
                anime.insert(name, files);
                continue;
            }
        }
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
        } else if matches!(
            video::class(&name),
            Some(video::Class::Video | video::Class::Companion(_))
        ) {
            loose_videos.push(root, name, path, meta);
        } else {
            skipped += 1;
        }
    }
    for (title, found) in loose.into_values() {
        if anime.contains_key(&title) {
            tracing::warn!("skipped loose files of {title}: an anime folder has that name");
            skipped += found.len();
            continue;
        }
        let (_, items) = series
            .entry(title.clone())
            .or_insert_with(|| (title, Vec::new()));
        items.extend(found);
    }
    let mut works = BTreeMap::new();
    for (path, (title, mut found)) in series {
        found.sort_by(|a, b| reader::natural_cmp(&a.name, &b.name));
        let chapters = chapters(root, &title, &found, known, &mut skipped);
        if !chapters.is_empty() {
            works.insert(
                path.clone(),
                ScannedWork {
                    path: PathBuf::from(path),
                    title,
                    kind: MediaKind::Manga,
                    chapters,
                },
            );
        }
    }
    add_anime(
        &mut works,
        anime,
        loose_videos,
        known,
        &mut budget,
        &mut skipped,
    );
    Ok((
        ScannedLibrary {
            folder: root.to_owned(),
            works: works.into_values().collect(),
        },
        skipped,
    ))
}

/// Adds the anime series folders and the loose videos to `works`, which
/// holds the manga works by path. Loose videos are grouped by title; a
/// title with no work yet takes the spelling of its first file, and one
/// that names a manga work is skipped.
fn add_anime(
    works: &mut BTreeMap<String, ScannedWork>,
    anime: BTreeMap<String, video::Files>,
    loose_videos: video::Files,
    known: &KnownFiles,
    budget: &mut usize,
    skipped: &mut usize,
) {
    for (path, files) in anime {
        let episodes = video::episodes(files, known, budget, skipped);
        if !episodes.is_empty() {
            works.insert(
                path.clone(),
                ScannedWork {
                    title: anime_title(&path),
                    path: PathBuf::from(path),
                    kind: MediaKind::Anime,
                    chapters: episodes.into_iter().map(|e| e.chapter).collect(),
                },
            );
        }
    }
    let mut by_title: BTreeMap<String, String> = BTreeMap::new();
    for episode in video::episodes(loose_videos, known, budget, skipped) {
        let title = episode
            .title
            .clone()
            .unwrap_or_else(|| episode.chapter.file.path.to_string_lossy().into_owned());
        let path = by_title
            .entry(title.to_lowercase())
            .or_insert_with(|| {
                works
                    .keys()
                    .find(|p| p.to_lowercase() == title.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| title.clone())
            })
            .clone();
        let work = works.entry(path.clone()).or_insert_with(|| ScannedWork {
            path: PathBuf::from(&path),
            title: title.clone(),
            kind: MediaKind::Anime,
            chapters: Vec::new(),
        });
        if work.kind == MediaKind::Anime {
            work.chapters.push(episode.chapter);
        } else {
            tracing::warn!(
                "skipped {}: a manga series has its title",
                episode.chapter.file.path.display()
            );
            *skipped += 1;
        }
    }
}

/// The display title of an anime series folder: what the parser reads,
/// or the folder name.
fn anime_title(name: &str) -> String {
    parser::anime::parse(name)
        .title
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.to_owned())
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
                scheme: HashScheme::Whole,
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

    use super::video::tests::{mkv, mp4};

    /// A video file `extra` bytes longer than its header.
    fn video(path: &Path, header: &[u8], extra: usize) {
        let mut bytes = header.to_vec();
        bytes.extend(std::iter::repeat_n(7u8, extra));
        write(path, &bytes);
    }

    const ASS: &[u8] = b"[Script Info]\nTitle: Example\n";
    const SRT: &[u8] = b"1\n00:00:01,000 --> 00:00:02,000\nHello\n";

    fn work<'a>(scan: &'a ScannedLibrary, path: &str) -> &'a ScannedWork {
        scan.works
            .iter()
            .find(|w| w.path == Path::new(path))
            .unwrap_or_else(|| panic!("no work {path} in {scan:#?}"))
    }

    fn episode<'a>(work: &'a ScannedWork, file: &str) -> &'a ScannedChapter {
        work.chapters
            .iter()
            .find(|c| c.file.path == Path::new(file))
            .unwrap_or_else(|| panic!("no episode {file} in {work:#?}"))
    }

    #[test]
    fn a_folder_of_videos_is_an_anime_work_with_episodes_and_companions() {
        use domain::library::CompanionRole::{Audio, Subtitle};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let kite = root.join("Paper Kite");
        video(&kite.join("Paper Kite - 01.mkv"), &mkv(), 10);
        video(&kite.join("Paper Kite - 02.mp4"), &mp4(), 20);
        write(&kite.join("Paper Kite - 01.en.ass"), ASS);
        write(&kite.join("Paper Kite - 01.Signs.pt-BR.srt"), SRT);
        video(&kite.join("Paper Kite - 01.ja.mka"), &mkv(), 5);
        write(&kite.join("Subs/Paper Kite - 02/English.ass"), ASS);
        write(&kite.join("Fonts/Example Sans.ttf"), b"font");
        write(&kite.join("loose.ttf"), b"font");
        write(&kite.join("Paper Kite - 03.mkv.part"), &mkv());
        write(&kite.join(".Paper Kite - 04.mkv"), &mkv());
        // Named as video, but not one: never taken by its extension.
        write(
            &kite.join("Paper Kite - 05.mkv"),
            b"#EXTM3U\nhttp://x.example.test/\n",
        );
        // Named as companions, but not ones.
        write(&kite.join("Paper Kite - 02.en.ass"), b"not a subtitle");
        write(&kite.join("Paper Kite - 02.ja.mka"), b"not matroska");
        write(&kite.join("notes.txt"), b"text");
        write(
            &kite.join("Paper Kite v01.cbz"),
            b"an archive in an anime folder",
        );

        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        assert_eq!(scan.works.len(), 1, "{scan:#?}");
        let work = work(&scan, "Paper Kite");
        assert_eq!(work.kind, MediaKind::Anime);
        assert_eq!(work.title, "Paper Kite");
        assert_eq!(work.chapters.len(), 2, "{work:#?}");
        let one = episode(work, "Paper Kite/Paper Kite - 01.mkv");
        assert_eq!(one.number.map(|n| n.to_string()).as_deref(), Some("1"));
        assert_eq!(one.volume, None);
        let video_of = |c: &ScannedChapter| c.video.clone().unwrap();
        let companions: Vec<_> = video_of(one)
            .companions
            .into_iter()
            .map(|c| {
                (
                    c.path.to_string_lossy().into_owned(),
                    c.role,
                    c.language,
                    c.label,
                )
            })
            .collect();
        assert_eq!(
            companions,
            [
                (
                    "Paper Kite/Paper Kite - 01.Signs.pt-BR.srt".to_owned(),
                    Subtitle,
                    Some("pt-BR".to_owned()),
                    Some("Signs".to_owned())
                ),
                (
                    "Paper Kite/Paper Kite - 01.en.ass".to_owned(),
                    Subtitle,
                    Some("en".to_owned()),
                    None
                ),
                (
                    "Paper Kite/Paper Kite - 01.ja.mka".to_owned(),
                    Audio,
                    Some("ja".to_owned()),
                    None
                ),
            ]
        );
        let two = episode(work, "Paper Kite/Paper Kite - 02.mp4");
        assert_eq!(two.number.map(|n| n.to_string()).as_deref(), Some("2"));
        let companions = video_of(two).companions;
        assert_eq!(companions.len(), 1, "{companions:#?}");
        assert_eq!(
            companions[0].path,
            Path::new("Paper Kite/Subs/Paper Kite - 02/English.ass")
        );
        assert_eq!(companions[0].label.as_deref(), Some("English"));
        assert_ne!(one.file.hash, two.file.hash);
        assert_eq!(one.file.size, mkv().len() as u64 + 10);
        // The part file, the playlist, the two false companions, the
        // notes and the archive; fonts and hidden files are not counted.
        assert_eq!(skipped, 6);

        // The store takes it, under the partial scheme.
        let store = storage::Store::open(root.join("db.sqlite3")).unwrap();
        store
            .upsert_library(scan, Timestamp::from_millis(1))
            .unwrap();
        let works = store.works(None).unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!(works[0].kind, MediaKind::Anime);
        for chapter in store.chapters(works[0].id).unwrap() {
            let extras = store.chapter_extras(chapter.id).unwrap().unwrap();
            assert_eq!(extras.hash_scheme, HashScheme::Partial);
        }
    }

    #[test]
    fn a_poster_does_not_make_an_anime_folder_a_manga_chapter() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        write(&root.join("Kite/poster.jpg"), b"image");
        write(&root.join("Kite/fanart.png"), b"image");
        write(&root.join("Kite/Kite.nfo"), b"metadata");
        write(&root.join("Lantern/001.png"), b"page");
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        assert_eq!(work(&scan, "Kite").kind, MediaKind::Anime);
        assert_eq!(work(&scan, "Lantern").kind, MediaKind::Manga);
        assert_eq!(skipped, 0, "artwork and metadata are not counted");
    }

    #[test]
    fn seasons_come_from_the_name_or_the_nearest_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(
            &root.join("Salt Road/Season 1/Salt Road - 01.mkv"),
            &mkv(),
            1,
        );
        video(
            &root.join("Salt Road/Season 2/Salt Road - 01.mkv"),
            &mkv(),
            2,
        );
        video(
            &root.join("Salt Road/Season 2/Salt Road S3E04.mkv"),
            &mkv(),
            3,
        );
        video(&root.join("Salt Road/Extras/Salt Road - 07.mkv"), &mkv(), 4);
        video(
            &root.join("Night Garden S2/Night Garden - 05.mkv"),
            &mkv(),
            5,
        );
        // Below the depth the scanner reads.
        video(&root.join("Salt Road/a/b/c/Salt Road - 09.mkv"), &mkv(), 6);
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let season = |w: &str, f: &str| {
            episode(work(&scan, w), f)
                .video
                .as_ref()
                .unwrap()
                .season
                .map(domain::episode::Season::get)
        };
        assert_eq!(
            season("Salt Road", "Salt Road/Season 1/Salt Road - 01.mkv"),
            Some(1)
        );
        assert_eq!(
            season("Salt Road", "Salt Road/Season 2/Salt Road - 01.mkv"),
            Some(2)
        );
        assert_eq!(
            season("Salt Road", "Salt Road/Season 2/Salt Road S3E04.mkv"),
            Some(3)
        );
        assert_eq!(
            season("Salt Road", "Salt Road/Extras/Salt Road - 07.mkv"),
            None
        );
        assert_eq!(
            season("Night Garden S2", "Night Garden S2/Night Garden - 05.mkv"),
            Some(2)
        );
        assert_eq!(work(&scan, "Night Garden S2").title, "Night Garden");
        assert_eq!(work(&scan, "Salt Road").chapters.len(), 4);
        assert_eq!(skipped, 1, "the folder past the depth");
    }

    #[test]
    fn extras_get_no_episode_number() {
        let dir = tempfile::tempdir().unwrap();
        video(&dir.path().join("Kite/Kite - 01.mkv"), &mkv(), 1);
        video(&dir.path().join("Kite/Kite - NCOP1.mkv"), &mkv(), 2);
        video(&dir.path().join("Kite/Kite - OVA 2.mkv"), &mkv(), 3);
        let scan = scan(dir.path(), &KnownFiles::new()).unwrap();
        let numbers: Vec<_> = scan.works[0]
            .chapters
            .iter()
            .map(|c| c.number.map(|n| n.to_string()))
            .collect();
        assert_eq!(numbers, [Some("1".to_owned()), None, None]);
    }

    #[test]
    fn loose_videos_are_grouped_by_title_and_join_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite - 01.mkv"), &mkv(), 1);
        video(&root.join("Kite - 02.mkv"), &mkv(), 2);
        write(&root.join("Kite - 02.en.srt"), SRT);
        video(&root.join("Salt Road/Salt Road - 01.mkv"), &mkv(), 3);
        video(&root.join("salt road - 02.webm"), &mkv(), 4);
        let scan = scan(root, &KnownFiles::new()).unwrap();
        let found: Vec<_> = scan
            .works
            .iter()
            .map(|w| {
                (
                    w.path.to_string_lossy().into_owned(),
                    w.kind,
                    w.chapters.len(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("Kite".to_owned(), MediaKind::Anime, 2),
                ("Salt Road".to_owned(), MediaKind::Anime, 2),
            ]
        );
        let two = episode(work(&scan, "Kite"), "Kite - 02.mkv");
        let companions = &two.video.as_ref().unwrap().companions;
        assert_eq!(companions.len(), 1);
        assert_eq!(companions[0].path, Path::new("Kite - 02.en.srt"));
        let store = storage::Store::open(root.join("db.sqlite3")).unwrap();
        store
            .upsert_library(scan, Timestamp::from_millis(1))
            .unwrap();
    }

    #[test]
    fn loose_files_never_join_a_series_of_the_other_kind() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        write(&root.join("Kite c01.cbz"), b"manga");
        write(&root.join("Lantern/Lantern v01.cbz"), b"manga");
        video(&root.join("Lantern - 01.mkv"), &mkv(), 2);
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let found: Vec<_> = scan
            .works
            .iter()
            .map(|w| {
                (
                    w.path.to_string_lossy().into_owned(),
                    w.kind,
                    w.chapters.len(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("Kite".to_owned(), MediaKind::Anime, 1),
                ("Lantern".to_owned(), MediaKind::Manga, 1),
            ]
        );
        assert_eq!(skipped, 2);
        let store = storage::Store::open(root.join("db.sqlite3")).unwrap();
        store
            .upsert_library(scan, Timestamp::from_millis(1))
            .unwrap();
    }

    #[test]
    fn unchanged_videos_keep_their_partial_hash_and_others_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Kite/Kite - 01.mkv");
        video(&file, &mkv(), 3);
        let first = scan(dir.path(), &KnownFiles::new()).unwrap();
        let chapter = first.works[0].chapters[0].file.clone();
        let stored = ContentHash::from_bytes([9; 32]);
        let known = |scheme| {
            KnownFiles::from([(
                chapter.path.clone(),
                Known {
                    size: chapter.size,
                    modified: chapter.modified,
                    hash: stored,
                    scheme,
                },
            )])
        };
        let hash_with = |known: &KnownFiles| {
            scan(dir.path(), known).unwrap().works[0].chapters[0]
                .file
                .hash
        };
        assert_eq!(hash_with(&known(HashScheme::Partial)), stored);
        // A whole-file digest is not a partial one.
        assert_eq!(hash_with(&known(HashScheme::Whole)), chapter.hash);
        // A different time means the file changed.
        let mut later = known(HashScheme::Partial);
        later.get_mut(&chapter.path).unwrap().modified = Timestamp::from_millis(1);
        assert_eq!(hash_with(&later), chapter.hash);
        // The header is read each time: a file no longer a video goes.
        write(&file, &[0; 15]);
        let mut same = known(HashScheme::Partial);
        let meta = fs::symlink_metadata(&file).unwrap();
        let entry = same.get_mut(&chapter.path).unwrap();
        entry.size = meta.len();
        entry.modified = timestamp(&meta);
        assert_eq!(scan(dir.path(), &same).unwrap().works.len(), 0);
    }

    #[test]
    fn a_large_video_is_read_only_at_its_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Kite/Kite - 01.mkv");
        video(&path, &mkv(), 0);
        let size = 3 * video::PARTIAL_SPAN;
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(size).unwrap();
        drop(file);
        let before = scan(dir.path(), &KnownFiles::new()).unwrap().works[0].chapters[0]
            .file
            .clone();
        assert_eq!(before.size, size);
        let poke = |at: u64| {
            use std::io::{Seek, Write};
            let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.seek(std::io::SeekFrom::Start(at)).unwrap();
            file.write_all(b"x").unwrap();
        };
        let hash = || {
            scan(dir.path(), &KnownFiles::new()).unwrap().works[0].chapters[0]
                .file
                .hash
        };
        poke(size / 2);
        assert_eq!(hash(), before.hash, "the middle is not read");
        poke(size - 1);
        assert_ne!(hash(), before.hash, "the tail is");
    }

    #[test]
    fn companions_over_their_cap_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        let sub = root.join("Kite/Kite - 01.en.ass");
        write(&sub, ASS);
        fs::OpenOptions::new()
            .write(true)
            .open(&sub)
            .unwrap()
            .set_len(video::MAX_SUBTITLE_BYTES + 1)
            .unwrap();
        let mut fits = ASS.to_vec();
        fits.resize(usize::try_from(video::MAX_SUBTITLE_BYTES).unwrap(), b'\n');
        write(&root.join("Kite/Kite - 01.ja.ass"), &fits);
        let audio = root.join("Kite/Kite - 01.ja.mka");
        write(&audio, &mkv());
        fs::OpenOptions::new()
            .write(true)
            .open(&audio)
            .unwrap()
            .set_len(video::MAX_AUDIO_BYTES + 1)
            .unwrap();
        write(&root.join("Kite/Kite - 01.de.ass"), b"");
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let companions = &scan.works[0].chapters[0].video.as_ref().unwrap().companions;
        let paths: Vec<_> = companions.iter().map(|c| c.path.clone()).collect();
        assert_eq!(paths, [PathBuf::from("Kite/Kite - 01.ja.ass")]);
        assert_eq!(skipped, 3);
    }

    #[test]
    fn a_video_takes_at_most_its_cap_of_companions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        for n in 0..video::MAX_COMPANIONS + 2 {
            write(&root.join(format!("Kite/Kite - 01.track{n}.ass")), ASS);
        }
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let companions = &scan.works[0].chapters[0].video.as_ref().unwrap().companions;
        assert_eq!(companions.len(), video::MAX_COMPANIONS);
        assert_eq!(skipped, 2);
    }

    #[cfg(unix)]
    #[test]
    fn links_and_special_files_are_never_read_as_videos() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&outside.path().join("Far - 01.mkv"), &mkv(), 1);
        write(&outside.path().join("Far - 01.en.ass"), ASS);
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        std::os::unix::fs::symlink(
            outside.path().join("Far - 01.mkv"),
            root.join("Kite/Kite - 02.mkv"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("Far - 01.en.ass"),
            root.join("Kite/Kite - 01.en.ass"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("Kite/Season 2")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("Far")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("Far - 01.mkv"),
            root.join("Far - 01.mkv"),
        )
        .unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("Kite/Kite - 03.mkv"))
            .status()
            .unwrap();
        assert!(made.success());
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        assert_eq!(scan.works.len(), 1, "{scan:#?}");
        let work = work(&scan, "Kite");
        assert_eq!(work.chapters.len(), 1);
        let video = work.chapters[0].video.as_ref().unwrap();
        assert_eq!(video.companions, []);
        assert_eq!(skipped, 1, "the FIFO; links are left out on purpose");
    }

    #[test]
    fn a_huge_series_folder_is_read_up_to_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let kite = dir.path().join("Kite");
        video(&kite.join("Kite - 01.mkv"), &mkv(), 1);
        write(&kite.join("other.txt"), b"x");
        let files = video::walk(dir.path(), &kite);
        assert_eq!((files.videos.len(), files.skipped), (1, 1));
        video(&kite.join("Kite - 02.mkv"), &mkv(), 1);
        let mut capped = video::Files::default();
        let mut left = 2;
        video::walk_into(dir.path(), &kite, 0, &mut capped, &mut left);
        assert_eq!((capped.videos.len(), capped.skipped), (2, 1));
        let mut none = video::Files::default();
        let mut left = 0;
        video::walk_into(dir.path(), &kite, 0, &mut none, &mut left);
        assert_eq!((none.videos.len(), none.skipped), (0, 3));
        // The cap holds across the folders of one series.
        let season = kite.join("Season 2");
        video(&season.join("Kite - 03.mkv"), &mkv(), 1);
        video(&season.join("Kite - 04.mkv"), &mkv(), 1);
        let mut two = video::Files::default();
        let mut left = 3;
        video::walk_into(dir.path(), &kite, 0, &mut two, &mut left);
        assert_eq!((two.videos.len(), two.skipped), (2, 2), "{left}");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_folders_and_files_are_counted_as_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        video(&root.join("Kite/Kite - 02.mkv"), &mkv(), 1);
        write(&root.join("Kite/Kite - 01.en.ass"), ASS);
        let locked_dir = root.join("Kite/Season 2");
        fs::create_dir_all(&locked_dir).unwrap();
        let locked = [
            root.join("Kite/Kite - 02.mkv"),
            root.join("Kite/Kite - 01.en.ass"),
            locked_dir,
        ];
        let set = |mode| {
            for path in &locked {
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        set(0o000);
        let scanned = scan_counted(root, &KnownFiles::new());
        set(0o755);
        let (scan, skipped) = scanned.unwrap();
        let work = work(&scan, "Kite");
        assert_eq!(work.chapters.len(), 1);
        assert_eq!(work.chapters[0].video.as_ref().unwrap().companions, []);
        assert_eq!(skipped, 3);
    }

    #[test]
    fn companions_with_no_video_are_counted_as_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        video(&root.join("Kite/Kite - 02.mkv"), &mkv(), 1);
        write(&root.join("Kite/English.ass"), ASS);
        write(&root.join("Kite/Kite - 02.en.ass"), ASS);
        let (scan, skipped) = scan_counted(root, &KnownFiles::new()).unwrap();
        let two = episode(work(&scan, "Kite"), "Kite/Kite - 02.mkv");
        assert_eq!(two.video.as_ref().unwrap().companions.len(), 1);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn a_stored_hash_needs_the_same_size_time_and_scheme() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("Atlas/Atlas c01.cbz"), b"content");
        video(&dir.path().join("Kite/Kite - 01.mkv"), &mkv(), 1);
        let first = scan(dir.path(), &KnownFiles::new()).unwrap();
        let stored = ContentHash::from_bytes([9; 32]);
        for work in &first.works {
            let file = &work.chapters[0].file;
            let scheme = if work.kind == MediaKind::Anime {
                HashScheme::Partial
            } else {
                HashScheme::Whole
            };
            let with = |size, modified, scheme| {
                let known = KnownFiles::from([(
                    file.path.clone(),
                    Known {
                        size,
                        modified,
                        hash: stored,
                        scheme,
                    },
                )]);
                let again = scan(dir.path(), &known).unwrap();
                again
                    .works
                    .iter()
                    .flat_map(|w| &w.chapters)
                    .find(|c| c.file.path == file.path)
                    .unwrap()
                    .file
                    .hash
            };
            let other = if scheme == HashScheme::Whole {
                HashScheme::Partial
            } else {
                HashScheme::Whole
            };
            let (size, modified) = (file.size, file.modified);
            assert_eq!(with(size, modified, scheme), stored, "{work:?}");
            assert_eq!(with(size + 1, modified, scheme), file.hash);
            assert_eq!(with(size, Timestamp::from_millis(1), scheme), file.hash);
            assert_eq!(with(size, modified, other), file.hash);
        }
    }

    #[test]
    fn the_item_budget_holds_for_videos() {
        let dir = tempfile::tempdir().unwrap();
        video(&dir.path().join("Kite/Kite - 01.mkv"), &mkv(), 1);
        video(&dir.path().join("Kite/Kite - 02.mkv"), &mkv(), 2);
        let files = video::walk(dir.path(), &dir.path().join("Kite"));
        let (mut budget, mut skipped) = (1, 0);
        let episodes = video::episodes(files, &KnownFiles::new(), &mut budget, &mut skipped);
        assert_eq!((episodes.len(), budget, skipped), (1, 0, 1));
    }

    #[test]
    fn a_companion_named_with_an_emoji_does_not_stop_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        video(&root.join("Kite/Kite - 01.mkv"), &mkv(), 1);
        write(&root.join("Kite/Kite - 01.\u{2764}\u{fe0f}.ass"), ASS);
        write(&root.join("Kite/Kite - 01.a\u{200d}b.en.ass"), ASS);
        let scan = scan(root, &KnownFiles::new()).unwrap();
        assert_eq!(
            scan.works[0].chapters[0]
                .video
                .as_ref()
                .unwrap()
                .companions
                .len(),
            2
        );
        let store = storage::Store::open(root.join("db.sqlite3")).unwrap();
        store
            .upsert_library(scan, Timestamp::from_millis(1))
            .unwrap();
    }
    #[test]
    fn a_file_only_named_as_a_video_does_not_hide_a_manga_series() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("Lantern/Lantern v01.cbz"), b"manga");
        write(&root.join("Lantern/trailer.mkv"), b"not a video");
        write(&root.join("Atlas/Atlas c01/001.png"), b"page");
        write(
            &root.join("Atlas/Atlas c01/promo.mp4"),
            b"not a video either",
        );
        let scan = scan(root, &KnownFiles::new()).unwrap();
        assert_eq!(work(&scan, "Lantern").kind, MediaKind::Manga);
        assert_eq!(work(&scan, "Lantern").chapters.len(), 1);
        assert_eq!(work(&scan, "Atlas").kind, MediaKind::Manga);
        assert_eq!(work(&scan, "Atlas").chapters.len(), 1);
    }
}
