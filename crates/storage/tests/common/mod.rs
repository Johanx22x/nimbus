// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Fictional fixtures shared by the storage tests.

#![allow(dead_code)] // Each test binary uses a different part.

use std::path::{Path, PathBuf};

use domain::library::{
    ChapterFile, ContentHash, MediaKind, ScannedChapter, ScannedLibrary, ScannedWork,
};
use domain::time::Timestamp;
use storage::Store;
use tempfile::TempDir;

/// A store in a fresh temporary directory, removed when dropped.
pub struct Fixture {
    pub store: Store,
    pub dir: TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("data").join("library.sqlite3")).unwrap();
        Self { store, dir }
    }

    pub fn db_path(&self) -> PathBuf {
        self.store.path().to_owned()
    }
}

/// A stand-in for a content digest: distinct seeds give distinct hashes.
pub fn hash(seed: &str) -> ContentHash {
    assert!(seed.len() <= 32, "seed too long");
    let mut bytes = [0u8; 32];
    bytes[..seed.len()].copy_from_slice(seed.as_bytes());
    ContentHash::from_bytes(bytes)
}

pub fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

/// A chapter file whose content is identified by `seed`.
pub fn chapter(path: &str, number: Option<&str>, seed: &str) -> ScannedChapter {
    ScannedChapter {
        volume: None,
        number: number.map(|n| n.parse().unwrap()),
        title: None,
        file: ChapterFile {
            path: PathBuf::from(path),
            size: 1000 + seed.len() as u64,
            modified: at(1_000),
            hash: hash(seed),
        },
        video: None,
    }
}

pub fn work(path: &str, title: &str, chapters: Vec<ScannedChapter>) -> ScannedWork {
    ScannedWork {
        path: PathBuf::from(path),
        title: title.to_owned(),
        kind: MediaKind::Manga,
        chapters,
    }
}

pub fn library(folder: &Path, works: Vec<ScannedWork>) -> ScannedLibrary {
    ScannedLibrary {
        folder: folder.to_owned(),
        works,
    }
}

/// Two fictional series, three chapters in all.
pub fn sample(folder: &Path) -> ScannedLibrary {
    library(
        folder,
        vec![
            work(
                "Example Series",
                "Example Series",
                vec![
                    chapter("Example Series/ch1.cbz", Some("1"), "ex-1"),
                    chapter("Example Series/ch2.cbz", Some("2"), "ex-2"),
                ],
            ),
            work(
                "見本の物語",
                "見本の物語",
                vec![chapter("見本の物語/第1話.cbz", Some("1"), "jp-1")],
            ),
        ],
    )
}

/// `unix`, an absolute Unix path such as `/lib`: itself on Unix, on
/// drive `C:` (`C:\lib`) on Windows, so a test means the same folder on
/// both.
pub fn abs(unix: &str) -> PathBuf {
    assert!(unix.starts_with('/'), "{unix:?}");
    if cfg!(unix) {
        PathBuf::from(unix)
    } else {
        PathBuf::from(format!("C:{}", unix.replace('/', "\\")))
    }
}
