// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Folders of images, and `reader::open` choosing the format.

mod common;

use std::fs;
use std::path::Path;

use common::{EpubStyle, epub, png, stored, zip};
use reader::{BookLimits, Direction, FolderSource, PageSource, ReaderError};

fn write(dir: &Path, name: &str, data: &[u8]) {
    fs::write(dir.join(name), data).unwrap();
}

#[test]
fn folder_pages_come_in_natural_order() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["10.jpg", "2.png", "1.webp", "cover.gif"] {
        write(dir.path(), name, &png(1, 1));
    }
    write(dir.path(), "notes.txt", b"not a page");
    write(dir.path(), ".thumb.png", &png(1, 1));
    write(dir.path(), "bonus.cbz", &zip(&[stored("x.png", png(1, 1))]));
    fs::create_dir(dir.path().join("sub")).unwrap();
    write(&dir.path().join("sub"), "0.png", &png(1, 1));

    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(names, ["1.webp", "2.png", "10.jpg", "cover.gif"]);
    assert_eq!(source.read_page(0).unwrap(), png(1, 1));
}

#[cfg(unix)]
#[test]
fn symlinks_in_a_folder_are_skipped_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.png", &png(1, 1));
    write(dir.path(), "1.png", &png(1, 1));
    std::os::unix::fs::symlink(outside.path().join("secret.png"), dir.path().join("2.png"))
        .unwrap();
    // A link that does not look like a page is not counted.
    std::os::unix::fs::symlink(outside.path(), dir.path().join("elsewhere")).unwrap();
    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    let names: Vec<_> = source.pages().iter().map(|p| &*p.name).collect();
    assert_eq!(names, ["1.png"]);
    assert_eq!(source.skipped(), 1);
}

#[cfg(unix)]
#[test]
fn a_page_swapped_for_a_link_after_listing_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "1.png", &png(1, 1));
    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    fs::remove_file(dir.path().join("1.png")).unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.path().join("1.png")).unwrap();
    assert!(matches!(
        source.read_page(0),
        Err(ReaderError::Symlink { .. })
    ));
}

#[cfg(unix)]
#[test]
fn non_utf8_names_are_skipped_and_counted() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "1.png", &png(1, 1));
    let bad = OsStr::from_bytes(b"p\xff.png");
    fs::write(dir.path().join(bad), png(1, 1)).unwrap();
    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    assert_eq!(source.len(), 1);
    assert_eq!(source.skipped(), 1);
}

#[cfg(unix)]
#[test]
fn a_page_swapped_for_a_fifo_fails_instead_of_hanging() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "1.png", &png(1, 1));
    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    let page = dir.path().join("1.png");
    fs::remove_file(&page).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&page)
        .status()
        .unwrap();
    assert!(made.success());
    // A blocking open of a FIFO with no writer never returns, so run the
    // read on its own thread and give up on it after a while.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(source.read_page(0).map(|b| b.len()));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("reading a FIFO hung");
    assert!(matches!(result, Err(ReaderError::Io(_))), "{result:?}");
}

#[test]
fn folder_entry_count_and_file_size_are_capped() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5 {
        write(dir.path(), &format!("{i}.png"), &png(1, 1));
    }
    let few = BookLimits {
        max_entries: 4,
        ..BookLimits::default()
    };
    assert!(matches!(
        FolderSource::open(dir.path(), few),
        Err(ReaderError::TooManyEntries { limit: 4, .. })
    ));
    let small = BookLimits {
        max_entry_size: 10,
        ..BookLimits::default()
    };
    assert!(matches!(
        FolderSource::open(dir.path(), small),
        Err(ReaderError::EntryTooLarge { limit: 10, .. })
    ));
}

#[test]
fn a_file_grown_after_listing_is_capped_on_read() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "1.png", &[0; 10]);
    let limits = BookLimits {
        max_entry_size: 100,
        ..BookLimits::default()
    };
    let source = FolderSource::open(dir.path(), limits).unwrap();
    write(dir.path(), "1.png", &[0; 500]);
    assert!(matches!(
        source.read_page(0),
        Err(ReaderError::EntryTooLarge { size: 101, .. })
    ));
}

#[test]
fn empty_folder_has_no_pages() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        FolderSource::open(dir.path(), BookLimits::default()),
        Err(ReaderError::NoPages)
    ));
}

#[test]
fn open_picks_the_format() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.cbz");
    fs::write(
        &book,
        zip(&[stored("a.png", png(1, 1)), stored("b.png", png(1, 1))]),
    )
    .unwrap();
    assert_eq!(reader::open(&book, BookLimits::default()).unwrap().len(), 2);

    // An EPUB is recognised by its first entry, whatever its extension.
    let ebook = dir.path().join("book.zip");
    fs::write(&ebook, epub(EpubStyle::FixedXhtml, &[png(1, 1)], true)).unwrap();
    let source = reader::open(&ebook, BookLimits::default()).unwrap();
    assert_eq!(source.direction(), Some(Direction::RightToLeft));

    let pages = dir.path().join("pages");
    fs::create_dir(&pages).unwrap();
    write(&pages, "1.png", &png(1, 1));
    assert_eq!(
        reader::open(&pages, BookLimits::default()).unwrap().len(),
        1
    );

    let text = dir.path().join("x.cbz");
    fs::write(&text, b"plain text").unwrap();
    assert!(matches!(
        reader::open(&text, BookLimits::default()),
        Err(ReaderError::MalformedArchive(_))
    ));
}

#[cfg(unix)]
#[test]
fn open_refuses_links_fifos_and_devices_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.cbz");
    write(dir.path(), "book.cbz", &zip(&[stored("1.png", png(1, 1))]));
    assert!(reader::open(&book, BookLimits::default()).is_ok());

    let link = dir.path().join("link.cbz");
    std::os::unix::fs::symlink(&book, &link).unwrap();
    assert!(reader::open(&link, BookLimits::default()).is_err());
    let folder_link = dir.path().join("pages");
    std::os::unix::fs::symlink(dir.path(), &folder_link).unwrap();
    assert!(reader::open(&folder_link, BookLimits::default()).is_err());

    // A plain open of a FIFO with no writer blocks forever.
    let fifo = dir.path().join("fifo.cbz");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    assert!(reader::open(&fifo, BookLimits::default()).is_err());
    assert!(reader::ArchiveSource::open(&fifo, BookLimits::default()).is_err());
    assert!(reader::open(Path::new("/dev/zero"), BookLimits::default()).is_err());
}

#[test]
fn pages_are_read_from_the_folder_that_was_opened_even_after_a_swap() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book");
    let other = dir.path().join("other");
    fs::create_dir(&book).unwrap();
    fs::create_dir(&other).unwrap();
    write(&book, "1.png", &png(1, 1));
    write(&other, "1.png", &png(3, 3));
    let source = FolderSource::open(&book, BookLimits::default()).unwrap();
    // Swap the folder for another with the same page names. Windows
    // refuses to move a folder that is held, which is what keeps its
    // path naming it there.
    let moved = fs::rename(&book, dir.path().join("moved"));
    if cfg!(windows) {
        assert!(moved.is_err());
    } else {
        moved.unwrap();
        fs::rename(&other, &book).unwrap();
    }
    assert_eq!(source.read_page(0).unwrap(), png(1, 1));
}

/// Windows has no `O_NOFOLLOW`: a page swapped for a link is refused
/// from the opened reparse point, and a link to a book or a folder is
/// never opened as one. Making links needs an administrator or
/// Developer Mode, which the CI runner has.
#[cfg(windows)]
#[test]
fn links_are_refused_on_windows() {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.png", &png(2, 2));
    write(dir.path(), "1.png", &png(1, 1));
    let source = FolderSource::open(dir.path(), BookLimits::default()).unwrap();
    fs::remove_file(dir.path().join("1.png")).unwrap();
    symlink_file(outside.path().join("secret.png"), dir.path().join("1.png")).unwrap();
    assert!(matches!(
        source.read_page(0),
        Err(ReaderError::Symlink { .. })
    ));

    let book = outside.path().join("book.cbz");
    write(
        outside.path(),
        "book.cbz",
        &zip(&[stored("1.png", png(1, 1))]),
    );
    let link = dir.path().join("link.cbz");
    symlink_file(&book, &link).unwrap();
    assert!(reader::open(&book, BookLimits::default()).is_ok());
    assert!(reader::open(&link, BookLimits::default()).is_err());
    let folder_link = dir.path().join("pages");
    symlink_dir(outside.path(), &folder_link).unwrap();
    assert!(reader::open(&folder_link, BookLimits::default()).is_err());
    // The folder a user picks may be a link: `FolderSource::open`
    // follows it.
    assert_eq!(
        FolderSource::open(&folder_link, BookLimits::default())
            .unwrap()
            .pages()
            .len(),
        1
    );
}
