// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a picked torrent, as the user chooses among them before
//! the download starts (flow F3), without the screen.
//!
//! Each entry is one thing the library can hold: an archive the reader
//! opens (`.cbz`, `.zip`, `.epub`, `.pdf`), a RAR, 7z or tar archive placement
//! repacks as a CBZ (`.cbr`, `.rar`, `.cb7`, `.7z`, `.cbt`, `.tar`; ADR
//! 0028) when the system has `bsdtar`, a folder of page images taken
//! whole, or a file it cannot read. Unreadable files are listed, marked,
//! and never selected: ADR 0020 keeps them out of the library, so
//! downloading them would only fill the disk. Without `bsdtar` a RAR,
//! 7z or tar archive is unreadable too, and marked as needing it. Only
//! names are known before the download, so a ZIP under one of those
//! names counts as one of them here; placement tells it by its bytes.
//! Hidden files (a leading dot, `__MACOSX`) count as unreadable, as the
//! library scanner skips them.
//!
//! Each entry's name is read as a release name ([`parser::release`]) and
//! compared with what the library has ([`Holdings`]); the readable ones
//! the library lacks start selected, one per volume or chapter range: a
//! second copy of the same numbers starts left out. Building the list
//! and every selection change are linear in the number of files, and a
//! toggle is constant, so a torrent of thousands of files stays quick.

use std::collections::{HashMap, HashSet};

use parser::{
    matching::{Comparison, Coverage, Holdings, Ownership},
    release,
};
use torrent::metainfo::Metainfo;

use super::repack;
use super::scan::{ARCHIVES, IMAGES};

pub mod anime;

/// What the reader makes of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// An archive the reader opens.
    Archive,
    /// A RAR, 7z or tar archive, repacked as a CBZ when placed.
    Repacked,
    /// A RAR, 7z or tar archive, with no `bsdtar` to repack it: not
    /// readable.
    NeedsBsdtar,
    /// A folder of page images.
    Images,
    /// A file the reader cannot open.
    Unreadable,
}

/// One row of the choice.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Its path inside the torrent, on one line, for display only.
    pub name: String,
    /// Indices into [`Metainfo::files`] it stands for: one for a file,
    /// every image for a folder of images.
    pub files: Vec<usize>,
    /// Its size, every file of it together.
    pub size: u64,
    /// What the reader makes of it.
    pub kind: Kind,
    /// The volumes and chapters its name holds.
    pub coverage: Coverage,
    /// The library compared with it.
    pub comparison: Comparison,
}

impl Entry {
    /// Whether it can be chosen: only what the reader opens, as it is or
    /// once repacked.
    #[must_use]
    pub fn readable(&self) -> bool {
        !matches!(self.kind, Kind::Unreadable | Kind::NeedsBsdtar)
    }

    /// Whether the library has all of it.
    #[must_use]
    pub fn owned(&self) -> bool {
        self.comparison.ownership == Ownership::Owned
    }
}

/// The entries of a torrent and which are chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    entries: Vec<Entry>,
    chosen: Vec<bool>,
    bytes: u64,
    count: usize,
}

impl Choice {
    /// The entries of `metainfo`, padding left out, in the torrent's
    /// order, with the readable ones the library lacks (by `have`)
    /// chosen, the first only of entries with the same numbers. An entry
    /// with no number cannot be compared, and is chosen when readable:
    /// the user asked for this torrent. RAR, 7z and tar archives are
    /// readable when `repacks`, as when the system has `bsdtar`.
    #[must_use]
    pub fn new(metainfo: &Metainfo, have: &Holdings, repacks: bool) -> Self {
        let mut entries: Vec<Entry> = Vec::new();
        // The image folders met so far, by their path.
        let mut folders: HashMap<&[String], usize> = HashMap::new();
        for file in metainfo.files.iter().filter(|f| !f.pad) {
            let Some((last, parent)) = file.path.split_last() else {
                continue;
            };
            let hidden = file.path.iter().any(|c| hidden(c));
            let ext = extension(last);
            let kind = match ext.as_deref() {
                _ if hidden => Kind::Unreadable,
                Some(e) if ARCHIVES.contains(&e) => Kind::Archive,
                Some(e) if repack::repackable_extension(e) && repacks => Kind::Repacked,
                Some(e) if repack::repackable_extension(e) => Kind::NeedsBsdtar,
                Some(e) if IMAGES.contains(&e) => Kind::Images,
                _ => Kind::Unreadable,
            };
            if kind == Kind::Images {
                if let Some(&at) = folders.get(parent) {
                    let entry = &mut entries[at];
                    entry.files.push(file.index);
                    entry.size = entry.size.saturating_add(file.length);
                    continue;
                }
                folders.insert(parent, entries.len());
                // Pages at the top of the torrent belong to its folder.
                let label = parent.last().map_or(metainfo.name.as_str(), String::as_str);
                let shown = if parent.is_empty() {
                    metainfo.name.clone()
                } else {
                    parent.join("/")
                };
                entries.push(entry(&shown, label, file.index, file.length, kind, have));
            } else {
                let stem = match &ext {
                    Some(e) => &last[..last.len() - e.len() - 1],
                    None => last.as_str(),
                };
                entries.push(entry(
                    &file.path.join("/"),
                    stem,
                    file.index,
                    file.length,
                    kind,
                    have,
                ));
            }
        }
        // A second entry with the same numbers is another copy of what
        // the first brings (a .cbz and an .epub of one volume): only the
        // first starts chosen. Entries with no number cannot be told
        // apart, and each is taken.
        let mut taken: HashSet<Coverage> = HashSet::new();
        let chosen: Vec<bool> = entries
            .iter()
            .map(|e| {
                e.readable() && !e.owned() && (e.coverage.is_unknown() || taken.insert(e.coverage))
            })
            .collect();
        let mut choice = Self {
            entries,
            chosen,
            bytes: 0,
            count: 0,
        };
        choice.recount();
        choice
    }

    fn recount(&mut self) {
        let (bytes, count) = self
            .entries
            .iter()
            .zip(&self.chosen)
            .filter(|(_, on)| **on)
            .fold((0u64, 0usize), |(b, c), (e, _)| {
                (b.saturating_add(e.size), c + 1)
            });
        self.bytes = bytes;
        self.count = count;
    }

    /// The entries, in order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Whether the entry at `ix` is chosen.
    #[must_use]
    pub fn is_chosen(&self, ix: usize) -> bool {
        self.chosen.get(ix).copied().unwrap_or(false)
    }

    /// Chooses the entry at `ix`, or leaves it out. An unreadable entry
    /// is never chosen. Returns whether anything changed.
    pub fn set(&mut self, ix: usize, on: bool) -> bool {
        let (Some(entry), Some(slot)) = (self.entries.get(ix), self.chosen.get_mut(ix)) else {
            return false;
        };
        if *slot == on || (on && !entry.readable()) {
            return false;
        }
        *slot = on;
        if on {
            self.bytes = self.bytes.saturating_add(entry.size);
            self.count += 1;
        } else {
            self.bytes = self.bytes.saturating_sub(entry.size);
            self.count -= 1;
        }
        true
    }

    /// Flips the entry at `ix`, as a click on it does.
    pub fn toggle(&mut self, ix: usize) -> bool {
        let on = !self.is_chosen(ix);
        self.set(ix, on)
    }

    /// Chooses every readable entry.
    pub fn all(&mut self) {
        for (slot, entry) in self.chosen.iter_mut().zip(&self.entries) {
            *slot = entry.readable();
        }
        self.recount();
    }

    /// Leaves every entry out.
    pub fn none(&mut self) {
        self.chosen.fill(false);
        self.bytes = 0;
        self.count = 0;
    }

    /// How many entries are chosen.
    #[must_use]
    pub fn count(&self) -> usize {
        self.count
    }

    /// The size of the chosen entries.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The torrent's files of the chosen entries, as indices into
    /// [`Metainfo::files`], in order: what the engine is asked for.
    #[must_use]
    pub fn files(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .entries
            .iter()
            .zip(&self.chosen)
            .filter(|(_, on)| **on)
            .flat_map(|(e, _)| e.files.iter().copied())
            .collect();
        out.sort_unstable();
        out
    }
}

fn entry(shown: &str, label: &str, index: usize, size: u64, kind: Kind, have: &Holdings) -> Entry {
    let coverage = if matches!(kind, Kind::Unreadable | Kind::NeedsBsdtar) {
        Coverage::default()
    } else {
        Coverage::of(&release::parse(label))
    };
    Entry {
        name: domain::text::single_line(shown),
        files: vec![index],
        size,
        kind,
        comparison: have.compare(&coverage),
        coverage,
    }
}

/// The lowercase extension of a file name, if it has one.
fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// A name the library scanner skips.
fn hidden(name: &str) -> bool {
    name.starts_with('.') || name == "__MACOSX"
}

#[cfg(test)]
mod tests {
    use parser::manga::Number;

    use super::*;
    use crate::services::downloads::tests::torrent_bytes;

    fn metainfo(files: &[(&str, usize)]) -> Metainfo {
        Metainfo::from_torrent(&torrent_bytes("Example Manga", files, 1)).unwrap()
    }

    fn have(volumes: &[u32]) -> Holdings {
        Holdings {
            volumes: volumes.iter().map(|&v| Number::whole(v)).collect(),
            chapters: std::collections::BTreeSet::default(),
        }
    }

    #[test]
    fn readable_files_the_library_lacks_start_chosen() {
        let m = metainfo(&[
            ("Example Manga v01.cbz", 100),
            ("Example Manga v02.CBZ", 200),
            ("Example Manga v03.cbr", 300),
            ("Example Manga v04.epub", 400),
            ("notes.txt", 5),
            ("Extras/cover.cbz", 7),
        ]);
        let c = Choice::new(&m, &have(&[1]), false);
        let kinds: Vec<Kind> = c.entries().iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Archive,
                Kind::Archive,
                Kind::NeedsBsdtar,
                Kind::Archive,
                Kind::Unreadable,
                Kind::Archive
            ]
        );
        let chosen: Vec<bool> = (0..6).map(|i| c.is_chosen(i)).collect();
        // v01 is on disk; v03 (no bsdtar) and the notes cannot be read;
        // the cover has no number and is taken.
        assert_eq!(chosen, [false, true, false, true, false, true]);
        assert_eq!(c.count(), 3);
        assert_eq!(c.bytes(), 607);
        assert_eq!(c.files(), [1, 3, 5]);
        assert_eq!(c.entries()[0].comparison.ownership, Ownership::Owned);
        assert_eq!(
            c.entries()[1].coverage.volumes.map(|r| r.start),
            Some(Number::whole(2))
        );
        assert_eq!(c.entries()[5].name, "Extras/cover.cbz");
    }

    #[test]
    fn a_pdf_volume_is_readable_and_chosen() {
        let m = metainfo(&[("Example Manga v05.pdf", 50), ("Example Manga v06.PDF", 60)]);
        let c = Choice::new(&m, &have(&[5]), false);
        assert!(c.entries().iter().all(|e| e.kind == Kind::Archive));
        assert_eq!(c.files(), [1]);
    }

    #[test]
    fn an_unreadable_file_is_never_chosen() {
        let m = metainfo(&[("Example Manga v01.cbr", 10), ("v02.cbz", 10)]);
        let mut c = Choice::new(&m, &Holdings::default(), false);
        assert!(!c.set(0, true));
        assert!(!c.toggle(0));
        c.all();
        assert!(!c.is_chosen(0) && c.is_chosen(1));
        assert_eq!(c.files(), [1]);
        c.none();
        assert_eq!((c.count(), c.bytes()), (0, 0));
        assert_eq!(c.files().len(), 0);
        assert!(c.toggle(1));
        assert_eq!((c.count(), c.bytes()), (1, 10));
    }

    #[test]
    fn a_folder_of_images_is_one_entry_named_by_its_folder() {
        let m = metainfo(&[
            ("Example Manga v05/001.jpg", 10),
            ("Example Manga v05/002.png", 20),
            ("Example Manga v05/info.txt", 1),
            ("Example Manga v06/001.webp", 30),
            (".hidden/001.jpg", 5),
            ("__MACOSX/v07.cbz", 5),
        ]);
        let c = Choice::new(&m, &have(&[6]), false);
        let names: Vec<&str> = c.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Example Manga v05",
                "Example Manga v05/info.txt",
                "Example Manga v06",
                ".hidden/001.jpg",
                "__MACOSX/v07.cbz"
            ]
        );
        let first = &c.entries()[0];
        assert_eq!(first.kind, Kind::Images);
        assert_eq!(
            (first.files.as_slice(), first.size),
            ([0, 1].as_slice(), 30)
        );
        assert_eq!(
            first.coverage.volumes.map(|r| r.start),
            Some(Number::whole(5))
        );
        assert!(c.entries()[2].owned());
        assert!(!c.entries()[3].readable() && !c.entries()[4].readable());
        assert_eq!(c.files(), [0, 1]);
    }

    #[test]
    fn a_second_copy_of_the_same_numbers_starts_left_out() {
        let m = metainfo(&[
            ("Example Manga v01.cbz", 10),
            ("Example Manga v01.epub", 10),
            ("Example Manga v01 (alt)/001.jpg", 10),
            ("Example Manga v02.cbz", 10),
            ("Extras/cover.cbz", 10),
            ("Extras/poster.cbz", 10),
            ("Example Manga v01 Extra.cbz", 10),
        ]);
        let c = Choice::new(&m, &Holdings::default(), false);
        let chosen: Vec<bool> = (0..c.entries().len()).map(|i| c.is_chosen(i)).collect();
        // The first v01 is taken, the other two are the same volume
        // again; files with no number cannot be told apart, so each is
        // taken; an extra is not the volume itself.
        assert_eq!(chosen, [true, false, false, true, true, true, true]);
        assert_eq!(c.count(), 5);
        assert_eq!(c.bytes(), 50);
    }

    #[test]
    fn nested_folders_of_pages_are_one_entry_each_by_their_own_folder() {
        let mut m = metainfo(&[
            ("Volume 01/Chapter 001/001.jpg", 10),
            ("Volume 01/Extra.cbz", 5),
            ("Volume 01/Chapter 002/001.jpg", 20),
            ("Volume 01/Chapter 001/002.jpg", 30),
            ("Volume 01/notes.cbz", 1),
            ("Example Manga v09.cbr", 7),
        ]);
        // Padding is never listed, whatever its name.
        m.files[4].pad = true;
        let c = Choice::new(&m, &Holdings::default(), false);
        let names: Vec<&str> = c.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Volume 01/Chapter 001",
                "Volume 01/Extra.cbz",
                "Volume 01/Chapter 002",
                "Example Manga v09.cbr"
            ]
        );
        let first = &c.entries()[0];
        assert_eq!(
            (first.files.as_slice(), first.size),
            ([0, 3].as_slice(), 40)
        );
        // Each folder is read by its own name.
        assert_eq!(
            first.coverage.chapters.map(|r| r.start),
            Some(Number::whole(1))
        );
        assert_eq!(
            c.entries()[2].coverage.chapters.map(|r| r.start),
            Some(Number::whole(2))
        );
        // What the reader cannot open is not read for numbers.
        assert!(c.entries()[3].coverage.is_unknown());
        // The engine is asked for the files in the torrent's order.
        assert_eq!(c.files(), [0, 1, 2, 3]);
    }

    #[test]
    fn names_are_shown_without_what_could_hide_or_reorder_them() {
        // The torrent crate refuses such names when it reads a torrent
        // (`torrent::names`); the list cleans them again, in case.
        let mut m = metainfo(&[("a.cbz", 10), ("b.exe", 10), ("c/001.jpg", 10)]);
        let paths = [
            vec!["Example\u{200b} Manga\n v01.cbz"],
            vec!["Example Manga v02\u{202e}zbc.exe"],
            vec!["Page\u{1b}s\u{2028}", "001.jpg"],
        ];
        for (file, path) in m.files.iter_mut().zip(paths) {
            file.path = path.into_iter().map(str::to_owned).collect();
        }
        let c = Choice::new(&m, &Holdings::default(), false);
        let names: Vec<&str> = c.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Example Manga v01.cbz",
                "Example Manga v02zbc.exe",
                "Page s"
            ]
        );
        // Read for numbers as it is shown.
        assert_eq!(
            c.entries()[0].coverage.volumes.map(|r| r.start),
            Some(Number::whole(1))
        );
        assert!(!c.entries()[1].readable());
    }

    #[test]
    fn choosing_what_is_chosen_changes_nothing() {
        let m = metainfo(&[("Example Manga v01.cbz", 10), ("Example Manga v02.cbz", 20)]);
        let mut c = Choice::new(&m, &Holdings::default(), false);
        assert!(!c.set(0, true), "already chosen");
        assert_eq!((c.count(), c.bytes()), (2, 30));
        assert!(c.set(0, false));
        assert!(!c.set(0, false));
        assert_eq!((c.count(), c.bytes()), (1, 20));
        assert!(!c.set(9, true), "no such entry");
        assert!(!c.is_chosen(9));
    }

    #[test]
    fn pages_at_the_top_take_the_torrent_name() {
        let m = metainfo(&[("001.jpg", 10), ("002.jpg", 10)]);
        let c = Choice::new(&m, &Holdings::default(), false);
        assert_eq!(c.entries().len(), 1);
        assert_eq!(c.entries()[0].name, "Example Manga");
        assert_eq!(c.files(), [0, 1]);
    }

    #[test]
    fn thousands_of_files_are_chosen_in_linear_time() {
        let names: Vec<String> = (0..5000)
            .map(|i| format!("Example Manga c{i:04}.cbz"))
            .collect();
        let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 1)).collect();
        let m = metainfo(&files);
        let started = std::time::Instant::now();
        let mut c = Choice::new(&m, &Holdings::default(), false);
        assert_eq!(c.count(), 5000);
        c.none();
        c.all();
        for i in 0..5000 {
            c.toggle(i);
        }
        assert_eq!(c.count(), 0);
        c.all();
        assert_eq!(c.files().len(), 5000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn rar_7z_and_tar_archives_are_chosen_when_they_can_be_repacked() {
        let m = metainfo(&[
            ("Example Manga v01.cbr", 100),
            ("Example Manga v02.RAR", 200),
            ("Example Manga v03.cb7", 300),
            ("Example Manga v04.7z", 400),
            ("Example Manga v05.cbt", 500),
            ("Example Manga v06.tar", 600),
        ]);
        let c = Choice::new(&m, &have(&[2]), true);
        assert!(c.entries().iter().all(|e| e.kind == Kind::Repacked));
        let chosen: Vec<bool> = (0..6).map(|i| c.is_chosen(i)).collect();
        assert_eq!(chosen, [true, false, true, true, true, true]);
        // The size is the archive's, as downloaded.
        assert_eq!(c.bytes(), 1900);
        assert_eq!(
            c.entries()[0].coverage.volumes.map(|r| r.start),
            Some(Number::whole(1))
        );
        let without = Choice::new(&m, &have(&[2]), false);
        assert!(
            without
                .entries()
                .iter()
                .all(|e| e.kind == Kind::NeedsBsdtar)
        );
        assert!(without.entries().iter().all(|e| !e.readable()));
        assert_eq!(without.count(), 0);
        let mut without = without;
        assert!(!without.set(0, true), "never chosen without bsdtar");
    }
}
