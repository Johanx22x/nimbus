// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Placement on a temporary downloads folder and database, with books
//! generated here: fictional titles, generated pages, nothing real.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use domain::download::{
    DownloadPurpose, DownloadSource, DownloadTarget, InfoHash, NewDownload, NewFile,
};
use domain::tracker::{RemoteId, TrackerKey};
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

use super::*;
use crate::services::repack::tests as repack_tests;

mod anime;

/// A disk with as much room as a test says, cloning blocks or not.
struct TestDisk {
    free: AtomicU64,
    clones: AtomicBool,
}

impl Disk for TestDisk {
    fn free_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.free.load(Ordering::SeqCst))
    }

    fn clones(&self) -> bool {
        self.clones.load(Ordering::SeqCst)
    }
}

struct Fx {
    dir: tempfile::TempDir,
    store: Store,
    disk: Arc<TestDisk>,
    scans: Arc<AtomicUsize>,
    placement: Arc<Placement>,
    /// What placement is given as its repacker; tests may take it away.
    repacker: Arc<Mutex<Option<Arc<Repacker>>>>,
}

/// What a file of a test torrent holds.
enum Content {
    Cbz(usize),
    Epub,
    Png(u32),
    Bytes(&'static [u8]),
    /// A RAR 4 archive of this many pages, stored.
    Rar4(usize),
    /// A RAR 5 archive of this many pages and a text file, stored.
    Rar5(usize),
}

fn cbz(pages: usize, seed: u32) -> Vec<u8> {
    let mut zip = ZipWriter::new(io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for i in 0..pages {
        zip.start_file(format!("{:03}.png", i + 1), options)
            .unwrap();
        zip.write_all(&crate::cbz::page_png(i, 20 + seed, 30))
            .unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A fictional EPUB 3 whose spine is its two images.
fn epub() -> Vec<u8> {
    let mut zip = ZipWriter::new(io::Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", stored).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/content.opf", stored).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="uid">urn:uuid:00000000-0000-4000-8000-000000000001</dc:identifier>
<dc:title>Example Manga</dc:title><dc:language>en</dc:language>
</metadata>
<manifest><item id="a" href="a.png" media-type="image/png"/><item id="b" href="b.png" media-type="image/png"/></manifest>
<spine><itemref idref="a"/><itemref idref="b"/></spine>
</package>"#,
    )
    .unwrap();
    for (name, i) in [("OEBPS/a.png", 0), ("OEBPS/b.png", 1)] {
        zip.start_file(name, stored).unwrap();
        zip.write_all(&crate::cbz::page_png(i, 20, 30)).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn bytes(content: &Content, seed: u32) -> Vec<u8> {
    match content {
        Content::Cbz(pages) => cbz(*pages, seed),
        Content::Epub => epub(),
        Content::Png(i) => crate::cbz::page_png(*i as usize, 16, 24),
        Content::Bytes(b) => b.to_vec(),
        Content::Rar4(pages) | Content::Rar5(pages) => {
            let seed = usize::try_from(seed).unwrap();
            let mut entries: Vec<(String, Vec<u8>)> = (0..*pages)
                .map(|i| (format!("page {}.png", i + 1), repack_tests::page(seed + i)))
                .collect();
            entries.push(("credits.txt".into(), b"Example Manga".to_vec()));
            let refs: Vec<(&str, &[u8])> = entries
                .iter()
                .map(|(n, d)| (n.as_str(), d.as_slice()))
                .collect();
            if matches!(content, Content::Rar4(_)) {
                repack_tests::rar4(&refs)
            } else {
                repack_tests::rar5(&refs)
            }
        }
    }
}

fn tracker() -> TrackerKey {
    TrackerKey::new("example-tracker").unwrap()
}

fn target(id: &str) -> DownloadTarget {
    DownloadTarget {
        tracker: tracker(),
        remote_id: domain::tracker::RemoteId::new(id).unwrap(),
    }
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        fs::create_dir_all(dir.path().join("Manga/.engine")).unwrap();
        fs::create_dir_all(dir.path().join("Anime/.engine")).unwrap();
        let disk = Arc::new(TestDisk {
            free: AtomicU64::new(u64::MAX / 2),
            clones: AtomicBool::new(true),
        });
        let scans = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&scans);
        // The system's bsdtar, without a sandbox, when there is one.
        let repacker = Arc::new(Mutex::new(
            crate::services::repack::tests::bsdtar()
                .map(|tool| Arc::new(Repacker::new(tool, repack::Limits::default()))),
        ));
        let given = Arc::clone(&repacker);
        let placement = Placement::new(PlacementSetup {
            store: store.clone(),
            downloads_folder: dir.path().join("Manga"),
            engine_root: dir.path().join("Manga/.engine"),
            anime: Some(AnimeFolders {
                downloads: dir.path().join("Anime"),
                engine_root: dir.path().join("Anime/.engine"),
            }),
            disk: Arc::clone(&disk) as Arc<dyn Disk>,
            scanned: Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
            repackers: Arc::new(move || given.lock().unwrap().clone()),
        });
        Self {
            dir,
            store,
            disk,
            scans,
            placement,
            repacker,
        }
    }

    fn manga(&self) -> PathBuf {
        self.dir.path().join("Manga")
    }

    fn engine_folder(&self, id: DownloadId) -> PathBuf {
        let hash = self.store.download(id).unwrap().unwrap().info_hash;
        self.manga().join(".engine").join(hash.to_string())
    }

    /// A complete download in placing, its files written in its engine
    /// folder as the engine leaves them.
    fn add(
        &self,
        seed: u8,
        title: Option<&str>,
        target: Option<DownloadTarget>,
        files: &[(&str, Content)],
    ) -> DownloadId {
        let contents: Vec<Vec<u8>> = files
            .iter()
            .enumerate()
            .map(|(i, (_, c))| bytes(c, u32::try_from(i).unwrap()))
            .collect();
        let new = NewDownload {
            info_hash: InfoHash::V1([seed; 20]),
            kind: MediaKind::Manga,
            name: "Example Manga".into(),
            source: DownloadSource::Torrent(b"d4:infod4:name1:aee".to_vec()),
            feed: None,
            release_title: "Example Manga v01-02".into(),
            target,
            work: None,
            work_title: title.map(str::to_owned),
            added_at: Timestamp::from_millis(1),
            purpose: DownloadPurpose::Download,
        };
        let list = files
            .iter()
            .zip(&contents)
            .enumerate()
            .map(|(i, ((path, _), data))| NewFile {
                index: u32::try_from(i).unwrap(),
                rel_path: PathBuf::from(path),
                size: data.len() as u64,
                selected: true,
                volumes: None,
                anime: None,
            })
            .collect();
        let id = self.store.download_add(&new, list).unwrap().id;
        self.store
            .download_set_state(id, DownloadState::Placing, None, Timestamp::from_millis(2))
            .unwrap();
        let folder = self.engine_folder(id);
        for ((path, _), data) in files.iter().zip(&contents) {
            let path = folder.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        id
    }

    fn files(&self, id: DownloadId) -> Vec<DownloadFile> {
        self.store.download_files(id).unwrap()
    }

    fn placed_path(&self, id: DownloadId, index: usize) -> PathBuf {
        let file = &self.files(id)[index];
        self.manga()
            .join(&file.placed.as_ref().expect("placed").path)
    }

    /// Every entry under the downloads folder but the engine's, relative.
    fn library(&self) -> Vec<String> {
        Self::entries(&self.manga())
    }

    /// Every file under `root` but the engine's, relative, in byte order.
    fn entries(root: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if rel == ".engine" {
                    continue;
                }
                // A link is listed, never followed.
                if fs::symlink_metadata(&path).unwrap().is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(rel);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    fn removed(&self, id: DownloadId) -> Download {
        self.store.download_remove(id, true).unwrap();
        self.store.download(id).unwrap().unwrap()
    }
}

fn three_books() -> [(&'static str, Content); 3] {
    [
        ("Example Manga v01.cbz", Content::Cbz(3)),
        ("Example Manga v02.epub", Content::Epub),
        ("notes.txt", Content::Bytes(b"read me")),
    ]
}

#[test]
fn readable_books_are_placed_scanned_and_linked() {
    let fx = Fx::new();
    let id = fx.add(
        1,
        Some("Example Manga"),
        Some(target("4242")),
        &three_books(),
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (2, 1));
    assert_eq!(placed.link, Link::Linked);
    assert_eq!(
        fx.library(),
        [
            "Example Manga/Example Manga v01.cbz",
            "Example Manga/Example Manga v02.epub",
        ]
    );
    let files = fx.files(id);
    assert_eq!(
        files.iter().map(|f| f.status).collect::<Vec<_>>(),
        [
            FileStatus::Placed,
            FileStatus::Placed,
            FileStatus::Unreadable
        ]
    );
    // A copy (a clone where the file system can): never the engine's
    // inode, which the engine opens for writing on every start.
    let engine = fx.engine_folder(id).join("Example Manga v01.cbz");
    let library = fx.placed_path(id, 0);
    let (a, b) = (
        fs::metadata(&engine).unwrap(),
        fs::metadata(&library).unwrap(),
    );
    assert_ne!((a.dev(), a.ino()), (b.dev(), b.ino()));
    assert_eq!(fs::read(&engine).unwrap(), fs::read(&library).unwrap());
    assert_eq!(
        files[0].placed.as_ref().unwrap().hash,
        hash_path(&engine).unwrap(),
        "the scanner's digest"
    );
    assert!(
        fx.engine_folder(id).join("notes.txt").exists(),
        "left in the engine copy"
    );
    // The folder was created, so it is recorded as Nimbus's.
    assert_eq!(
        fx.store
            .download_folders_created(MediaKind::Manga, &fx.manga())
            .unwrap(),
        [PathBuf::from("Example Manga")]
    );
    // Scanned: a work of two books, linked to the entry it was picked for.
    let work = placed.work.expect("a work");
    let stored = fx.store.work(work).unwrap().unwrap();
    assert_eq!(stored.path, Path::new("Example Manga"));
    assert_eq!(fx.store.chapters(work).unwrap().len(), 2);
    let link = fx.store.link(work, &tracker()).unwrap().unwrap();
    assert_eq!(link.remote_id.as_str(), "4242");
    assert_eq!(fx.store.download(id).unwrap().unwrap().work, Some(work));
    assert_eq!(
        fx.scans.load(Ordering::SeqCst),
        1,
        "the UI and sync are told"
    );
}

#[test]
fn placing_again_changes_nothing() {
    let fx = Fx::new();
    let id = fx.add(
        2,
        Some("Example Manga"),
        Some(target("4242")),
        &three_books(),
    );
    let first = fx.placement.place(id).unwrap();
    let records = fx.files(id);
    let second = fx.placement.place(id).unwrap();
    assert_eq!(second.work, first.work);
    assert_eq!(second.link, Link::AlreadyLinked);
    assert_eq!((second.placed, second.unreadable), (2, 1));
    assert_eq!(fx.files(id), records, "the records stay as they are");
    assert_eq!(fx.library().len(), 2, "no second copy");
}

#[test]
fn only_a_placing_download_is_placed() {
    let fx = Fx::new();
    let id = fx.add(3, Some("Example Manga"), None, &three_books());
    fx.store
        .download_set_state(id, DownloadState::Seeding, None, Timestamp::from_millis(3))
        .unwrap();
    assert!(matches!(fx.placement.place(id), Err(PlaceError::Gone)));
    fx.store.download_remove(id, false).unwrap();
    assert!(matches!(fx.placement.place(id), Err(PlaceError::Gone)));
    assert_eq!(fx.library(), Vec::<String>::new());
}

#[test]
fn a_file_matching_the_engines_made_before_a_crash_is_confirmed() {
    let fx = Fx::new();
    let id = fx.add(
        4,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    // The intent was recorded and the file made (here a hard link, the
    // same bytes as any copy); then the app stopped.
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    fs::hard_link(
        fx.engine_folder(id).join("v01.cbz"),
        fx.manga().join(intent),
    )
    .unwrap();
    fx.placement.place(id).unwrap();
    let file = &fx.files(id)[0];
    assert_eq!(file.status, FileStatus::Placed);
    assert_eq!(file.placed.as_ref().unwrap().path, intent, "no second name");
    assert_eq!(fx.library(), ["Example Manga/Example Manga v01.cbz"]);
}

#[test]
fn a_copy_renamed_before_a_crash_is_confirmed_and_its_leftovers_go() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add(
        5,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    fs::copy(
        fx.engine_folder(id).join("v01.cbz"),
        fx.manga().join(intent),
    )
    .unwrap();
    let part = fx.manga().join("Example Manga").join(part_name(id, 0));
    fs::write(&part, b"half a copy").unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(fx.files(id)[0].placed.as_ref().unwrap().path, intent);
    assert!(
        !part.exists(),
        "the temporary file of a copy cut short goes"
    );
}

#[test]
fn a_leftover_under_the_former_name_goes_too() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add(
        5,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    // Left by a crash before the rename (ADR 0036).
    let folder = fx.manga().join("Example Manga");
    let former = folder.join(part_name_of(domain::product::FORMER_BINARY, id, 0));
    fs::write(&former, b"half a copy").unwrap();
    // Another file's, not this one's.
    let other = folder.join(part_name_of(domain::product::FORMER_BINARY, id, 1));
    fs::write(&other, b"keep").unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(fx.files(id)[0].placed.as_ref().unwrap().path, intent);
    assert!(!former.exists());
    assert!(other.exists());
}

#[test]
fn an_intent_with_no_file_is_placed_again() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add(
        6,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    // The crash came between writing the temporary file and the rename.
    let part = fx.manga().join("Example Manga").join(part_name(id, 0));
    fs::write(&part, b"a whole copy, not renamed").unwrap();
    fx.placement.place(id).unwrap();
    let file = &fx.files(id)[0];
    assert_eq!(file.placed.as_ref().unwrap().path, intent);
    assert!(!part.exists());
    assert_eq!(
        fs::read(fx.manga().join(intent)).unwrap(),
        fs::read(fx.engine_folder(id).join("v01.cbz")).unwrap()
    );
}

#[test]
fn an_intent_over_a_file_of_the_users_is_dropped_and_the_file_left() {
    let fx = Fx::new();
    let id = fx.add(
        7,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    // The user put their own file there in between.
    fs::write(fx.manga().join(intent), b"the user's own book").unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(
        fs::read(fx.manga().join(intent)).unwrap(),
        b"the user's own book"
    );
    assert_eq!(
        fx.files(id)[0].placed.as_ref().unwrap().path,
        Path::new("Example Manga/Example Manga v01 (2).cbz")
    );
}

#[test]
fn a_users_file_is_never_overwritten_and_their_folder_never_recorded() {
    let fx = Fx::new();
    let users = fx.manga().join("Example Manga/Example Manga v01.cbz");
    fs::create_dir_all(users.parent().unwrap()).unwrap();
    fs::write(&users, cbz(1, 9)).unwrap();
    let before = fs::read(&users).unwrap();
    let id = fx.add(
        8,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbz", Content::Cbz(2))],
    );
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(&users).unwrap(), before, "untouched");
    assert_eq!(
        fx.library(),
        [
            "Example Manga/Example Manga v01 (2).cbz",
            "Example Manga/Example Manga v01.cbz",
        ]
    );
    assert_eq!(
        fx.store
            .download_folders_created(MediaKind::Manga, &fx.manga())
            .unwrap(),
        Vec::<PathBuf>::new(),
        "the folder was the user's"
    );
}

#[test]
fn unreadable_files_stay_in_the_engine_copy() {
    let fx = Fx::new();
    let id = fx.add(
        9,
        Some("Example Manga"),
        None,
        &[
            (
                "broken v01.cbz",
                Content::Bytes(b"PK\x03\x04 not really a zip"),
            ),
            ("v02.rar", Content::Bytes(b"Rar! made up")),
            ("empty v03.cbz", Content::Bytes(b"")),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (0, 3));
    assert_eq!(placed.link, Link::NoWork);
    assert_eq!(fx.library(), Vec::<String>::new(), "nothing placed");
    assert!(
        fx.files(id)
            .iter()
            .all(|f| f.status == FileStatus::Unreadable)
    );
    assert!(fx.engine_folder(id).join("v02.rar").exists());
}

/// A one-page PDF without a cross-reference table: the reader repairs it.
const TINY_PDF: &[u8] = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 36 54] >>\nendobj\n\
trailer\n<< /Root 1 0 R >>\n%%EOF\n";

#[test]
fn a_pdf_volume_is_placed_and_a_broken_one_is_not() {
    let fx = Fx::new();
    let id = fx.add(
        12,
        Some("Example Manga"),
        None,
        &[
            ("Example Manga v04.pdf", Content::Bytes(TINY_PDF)),
            (
                "Example Manga v05.pdf",
                Content::Bytes(b"%PDF-1.4 cut short"),
            ),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (1, 1));
    assert_eq!(fx.library(), ["Example Manga/Example Manga v04.pdf"]);
}

#[test]
fn hostile_names_never_leave_the_work_folder() {
    let fx = Fx::new();
    let id = fx.add(
        10,
        Some("../../Example: Escape/.."),
        None,
        &[
            ("..hidden v01.cbz", Content::Cbz(1)),
            ("Sub/CON.cbz", Content::Cbz(1)),
            ("\u{202e}zbc.10v.cbz", Content::Cbz(1)),
        ],
    );
    fx.placement.place(id).unwrap();
    let library = fx.library();
    assert_eq!(library.len(), 3, "{library:?}");
    for path in &library {
        let mut parts = Path::new(path).components();
        assert_eq!(
            parts.next(),
            Some(Component::Normal("Example - Escape".as_ref())),
            "{path}"
        );
        let name = parts.next().unwrap().as_os_str().to_str().unwrap();
        assert!(parts.next().is_none(), "{path}");
        assert!(!name.starts_with('.'), "{name}");
        assert!(!name.chars().any(domain::text::is_hidden), "{name:?}");
        assert!(
            torrent::names::check_component(name.as_bytes()).is_ok(),
            "{name:?}"
        );
    }
    assert!(!fx.dir.path().join("Escape").exists(), "nothing outside");
}

#[test]
fn no_space_holds_placement_before_anything_is_written() {
    let fx = Fx::new();
    fx.disk.free.store(FREE_SPACE_MARGIN, Ordering::SeqCst);
    let id = fx.add(11, Some("Example Manga"), None, &three_books());
    let Err(PlaceError::NoSpace { needed, available }) = fx.placement.place(id) else {
        panic!("placed without room");
    };
    assert_eq!(available, FREE_SPACE_MARGIN);
    assert!(needed > 0);
    assert_eq!(fx.library(), Vec::<String>::new());
    assert!(!fx.manga().join("Example Manga").exists());
    assert!(
        fx.files(id)
            .iter()
            .all(|f| f.status == FileStatus::Pending && f.intent.is_none())
    );
    // With room again it goes on.
    fx.disk.free.store(u64::MAX / 2, Ordering::SeqCst);
    assert_eq!(fx.placement.place(id).unwrap().placed, 2);
}

#[test]
fn without_block_clones_a_copy_is_placed() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add(
        12,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    let engine = fx.engine_folder(id).join("v01.cbz");
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    fx.placement.place(id).unwrap();
    let library = fx.placed_path(id, 0);
    let (a, b) = (
        fs::metadata(&engine).unwrap(),
        fs::metadata(&library).unwrap(),
    );
    assert_ne!(a.ino(), b.ino(), "a copy");
    assert_eq!(fs::read(&engine).unwrap(), fs::read(&library).unwrap());
    assert_eq!(b.permissions().mode() & 0o111, 0, "never executable");
    assert_eq!(
        fx.library(),
        ["Example Manga/Example Manga v01.cbz"],
        "no temporary file left"
    );
}

/// A source that ends before its recorded size (cut short while it was
/// copied) is never placed: the copy would be recorded with the wrong
/// size, and taken for the user's file ever after. Nor is a file of
/// another size than the one recorded.
#[test]
fn a_copy_of_another_size_is_never_placed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::write(&source, [7; 10]).unwrap();
    let out = open_dir(dir.path()).unwrap();
    for clone in [false, true] {
        let file = fs::File::open(&source).unwrap();
        let put = put(&file, 20, &out, "placed", ".part", clone);
        assert!(put.is_err(), "clone {clone}: {put:?}");
        assert!(!dir.path().join("placed").exists(), "clone {clone}");
        assert!(!dir.path().join(".part").exists(), "clone {clone}");
    }
    // Grown past its size: a copy takes only its size, and a clone, which
    // takes the whole file, is refused.
    fs::write(&source, [7; 30]).unwrap();
    for clone in [false, true] {
        let _ = fs::remove_file(dir.path().join("placed"));
        let file = fs::File::open(&source).unwrap();
        match put(&file, 20, &out, "placed", ".part", clone) {
            Ok(Some(_)) => assert_eq!(
                fs::read(dir.path().join("placed")).unwrap(),
                [7; 20],
                "clone {clone}"
            ),
            other => assert!(
                other.is_err() && !dir.path().join("placed").exists(),
                "clone {clone}: {other:?}"
            ),
        }
        assert!(!dir.path().join(".part").exists(), "clone {clone}");
    }
}

#[test]
fn a_placed_file_is_never_executable() {
    let fx = Fx::new();
    let id = fx.add(
        13,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    let engine = fx.engine_folder(id).join("v01.cbz");
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    fx.placement.place(id).unwrap();
    let mode = fs::metadata(fx.placed_path(id, 0))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0);
}

#[test]
fn images_become_a_folder_of_numbered_pages() {
    let fx = Fx::new();
    let id = fx.add(
        14,
        Some("Example Manga"),
        None,
        &[
            ("Example Manga v03/p10.png", Content::Png(2)),
            ("Example Manga v03/p2.png", Content::Png(1)),
            ("Example Manga v03/p1.png", Content::Png(0)),
            (
                "Example Manga v03/broken.png",
                Content::Bytes(b"not an image"),
            ),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (3, 1));
    let folder = "Example Manga/Example Manga v03";
    assert_eq!(
        fx.library(),
        [
            format!("{folder}/002.png"),
            format!("{folder}/003.png"),
            format!("{folder}/004.png"),
        ],
        "numbered in natural order; the broken page keeps its number"
    );
    // broken, p1, p2, p10: p1 is the second.
    assert_eq!(
        fs::read(fx.manga().join(folder).join("002.png")).unwrap(),
        fs::read(fx.engine_folder(id).join("Example Manga v03/p1.png")).unwrap()
    );
    let created = fx
        .store
        .download_folders_created(MediaKind::Manga, &fx.manga())
        .unwrap();
    assert!(created.contains(&PathBuf::from(folder)), "{created:?}");
    let work = placed.work.unwrap();
    assert_eq!(
        fx.store.chapters(work).unwrap().len(),
        1,
        "one chapter folder"
    );
    // Again: the same folder, nothing new.
    fx.placement.place(id).unwrap();
    assert_eq!(fx.library().len(), 3);
}

#[test]
fn a_work_linked_to_another_entry_is_left_for_the_user() {
    let fx = Fx::new();
    let first = fx.add(
        15,
        Some("Example Manga"),
        Some(target("1")),
        &[("v01.cbz", Content::Cbz(1))],
    );
    let work = fx.placement.place(first).unwrap().work.unwrap();
    let second = fx.add(
        16,
        Some("Example Manga"),
        Some(target("2")),
        &[("v02.cbz", Content::Cbz(1))],
    );
    let placed = fx.placement.place(second).unwrap();
    assert_eq!(placed.link, Link::Conflict);
    assert_eq!(
        fx.store
            .link(work, &tracker())
            .unwrap()
            .unwrap()
            .remote_id
            .as_str(),
        "1",
        "unchanged"
    );
}

#[test]
fn a_work_already_linked_to_the_entry_is_placed_into() {
    let fx = Fx::new();
    // The user's own folder of the work, under another name, linked.
    let users = fx
        .manga()
        .join("Example Series Folder/Example Manga v01.cbz");
    fs::create_dir_all(users.parent().unwrap()).unwrap();
    fs::write(&users, cbz(1, 3)).unwrap();
    worker::scan_folder(&fx.store, &fx.manga()).unwrap();
    let folder = fx.store.folders().unwrap().remove(0);
    let work = fx.store.works(Some(folder.id)).unwrap().remove(0);
    fx.store
        .set_link(TrackerLink {
            work: work.id,
            tracker: tracker(),
            remote_id: RemoteId::new("4242").unwrap(),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
    let id = fx.add(
        17,
        Some("Example Manga"),
        Some(target("4242")),
        &[("v02.cbz", Content::Cbz(1))],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!(placed.work, Some(work.id));
    assert_eq!(placed.link, Link::AlreadyLinked);
    assert!(
        fx.manga()
            .join("Example Series Folder/Example Series Folder v02.cbz")
            .exists()
    );
}

#[test]
fn removal_deletes_only_what_is_still_as_placed() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add(
        18,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1)), ("v02.cbz", Content::Cbz(2))],
    );
    fx.placement.place(id).unwrap();
    let (kept, gone) = (fx.placed_path(id, 0), fx.placed_path(id, 1));
    // The user edited one, and added a file of their own next to them.
    fs::OpenOptions::new()
        .append(true)
        .open(&kept)
        .unwrap()
        .write_all(b"!")
        .unwrap();
    let users = fx.manga().join("Example Manga/notes of mine.txt");
    fs::write(&users, b"mine").unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(kept.exists(), "a changed file is the user's now");
    assert!(!gone.exists());
    assert!(users.exists());
    assert!(
        fx.manga().join("Example Manga").is_dir(),
        "not empty, so kept"
    );
    assert_eq!(
        fx.store
            .download_folders_created(MediaKind::Manga, &fx.manga())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn removal_deletes_an_emptied_folder_the_app_created() {
    let fx = Fx::new();
    let id = fx.add(
        19,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(!fx.manga().join("Example Manga").exists());
    assert_eq!(
        fx.store
            .download_folders_created(MediaKind::Manga, &fx.manga())
            .unwrap(),
        Vec::<PathBuf>::new()
    );
    assert!(
        fx.engine_folder(id).join("v01.cbz").exists(),
        "the engine copy is not ours to delete here"
    );
}

#[test]
fn removal_keeps_a_file_replaced_with_the_same_size() {
    let fx = Fx::new();
    let id = fx.add(
        20,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    let len = fs::metadata(&path).unwrap().len();
    fs::remove_file(&path).unwrap();
    fs::write(&path, vec![b'x'; usize::try_from(len).unwrap()]).unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(path.exists(), "same size, other content: kept");
}

#[test]
fn removal_deletes_an_intent_only_file_that_is_the_engines_copy() {
    let fx = Fx::new();
    let id = fx.add(
        21,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    // As placement does: the root first, then the intent, then the link.
    fx.store.download_set_library_root(id, &fx.manga()).unwrap();
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let ours = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, ours).unwrap();
    fs::hard_link(fx.engine_folder(id).join("v01.cbz"), fx.manga().join(ours)).unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(!fx.manga().join(ours).exists());
}

#[test]
fn a_missing_downloads_folder_holds_placement() {
    let fx = Fx::new();
    let id = fx.add(22, Some("Example Manga"), None, &three_books());
    fs::rename(fx.manga(), fx.dir.path().join("away")).unwrap();
    assert!(matches!(
        fx.placement.place(id),
        Err(PlaceError::FolderUnavailable)
    ));
    assert!(!fx.manga().exists(), "never created again");
}

#[test]
fn a_download_with_no_title_gets_a_folder_of_its_own() {
    let fx = Fx::new();
    let id = fx.add(23, None, None, &[("v01.cbz", Content::Cbz(1))]);
    fx.placement.place(id).unwrap();
    assert_eq!(
        fx.library(),
        [format!(
            "Download {}/Download {} v01.cbz",
            id.raw(),
            id.raw()
        )]
    );
}

#[test]
fn removal_reads_the_folder_a_download_was_placed_into() {
    let fx = Fx::new();
    let id = fx.add(
        24,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let placed = fx.placed_path(id, 0);
    // The setting moved to another folder since, with a file of the
    // user's at the same relative path.
    let elsewhere = fx.dir.path().join("Elsewhere");
    let users = elsewhere.join("Example Manga/Example Manga v01.cbz");
    fs::create_dir_all(users.parent().unwrap()).unwrap();
    fs::copy(&placed, &users).unwrap();
    let moved = Placement::new(PlacementSetup {
        store: fx.store.clone(),
        downloads_folder: elsewhere.clone(),
        engine_root: elsewhere.join(".engine"),
        anime: None,
        disk: Arc::clone(&fx.disk) as Arc<dyn Disk>,
        scanned: Arc::new(|| {}),
        repackers: Arc::new(|| None),
    });
    let download = fx.removed(id);
    assert_eq!(download.library_root.as_deref(), Some(fx.manga().as_path()));
    assert!(moved.delete(&download));
    assert!(!placed.exists(), "deleted where it was placed");
    assert!(
        users.exists(),
        "the same name under the new setting is not ours"
    );
}

/// What librqbit 9.1.0 does to every selected file of a torrent it adds,
/// on each start (fastresume is off): opens it read and write, sets its
/// length, and writes again any piece that fails its hash.
fn engine_restart(file: &Path, rewrite: &[u8]) {
    use std::os::unix::fs::FileExt as _;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file)
        .unwrap();
    let len = f.metadata().unwrap().len();
    // Long enough for a coarse clock to tell the times apart.
    std::thread::sleep(std::time::Duration::from_millis(20));
    f.set_len(len).unwrap();
    f.write_all_at(rewrite, 0).unwrap();
}

#[test]
fn the_engine_restarting_never_changes_the_library_copy() {
    let fx = Fx::new();
    let id = fx.add(
        30,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(2))],
    );
    fx.placement.place(id).unwrap();
    let placed = fx.placed_path(id, 0);
    let before = fs::read(&placed).unwrap();
    engine_restart(&fx.engine_folder(id).join("v01.cbz"), b"PK!!");
    assert_eq!(
        fs::read(&placed).unwrap(),
        before,
        "the engine wrote into it"
    );
    // Still as placed, so removal with the library copy deletes it.
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(!placed.exists(), "still as placed, so deleted");
}

#[test]
fn removal_never_follows_a_work_folder_replaced_by_a_link() {
    let fx = Fx::new();
    let id = fx.add(
        31,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let name = fx.files(id)[0].placed.as_ref().unwrap().path.clone();
    // The user moved the work folder out of the downloads folder (times
    // kept) and left a link to it in its place.
    let moved = fx.dir.path().join("Moved");
    fs::rename(fx.manga().join("Example Manga"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, fx.manga().join("Example Manga")).unwrap();
    let outside = moved.join(name.file_name().unwrap());
    let download = fx.removed(id);
    fx.placement.delete(&download);
    assert!(
        outside.exists(),
        "deleted a file outside the downloads folder"
    );
    assert!(moved.is_dir());
}

/// Removes download `id` with its library copy, and whether the file at
/// `path` is still there.
fn kept_after_removal(fx: &Fx, id: DownloadId, path: &Path) -> bool {
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    path.exists()
}

#[test]
fn removal_keeps_a_file_whose_time_alone_changed() {
    let fx = Fx::new();
    let id = fx.add(
        32,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
        .unwrap();
    assert!(kept_after_removal(&fx, id, &path), "the time is checked");
}

#[test]
fn removal_keeps_a_file_edited_in_place_with_its_time_put_back() {
    use std::os::unix::fs::FileExt as _;
    let fx = Fx::new();
    let id = fx.add(
        33,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    // Same size, same time, other bytes.
    file.write_all_at(b"XX", 10).unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    assert!(kept_after_removal(&fx, id, &path), "the content is checked");
}

#[test]
fn removal_keeps_an_intent_only_file_of_the_same_size_but_not_the_engines() {
    let fx = Fx::new();
    let id = fx.add(
        34,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.store.download_set_library_root(id, &fx.manga()).unwrap();
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    let len = fs::metadata(fx.engine_folder(id).join("v01.cbz"))
        .unwrap()
        .len();
    fs::write(
        fx.manga().join(intent),
        vec![b'u'; usize::try_from(len).unwrap()],
    )
    .unwrap();
    assert!(kept_after_removal(&fx, id, &fx.manga().join(intent)));
}

#[test]
fn an_intent_over_a_users_file_of_the_same_size_is_dropped() {
    let fx = Fx::new();
    let id = fx.add(
        35,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    let len = fs::metadata(fx.engine_folder(id).join("v01.cbz"))
        .unwrap()
        .len();
    let users = vec![b'u'; usize::try_from(len).unwrap()];
    fs::write(fx.manga().join(intent), &users).unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(fx.manga().join(intent)).unwrap(), users);
    assert_eq!(
        fx.files(id)[0].placed.as_ref().unwrap().path,
        Path::new("Example Manga/Example Manga v01 (2).cbz")
    );
}

#[test]
fn removal_keeps_a_folder_of_the_users_even_once_empty() {
    let fx = Fx::new();
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let id = fx.add(
        36,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    assert!(!kept_after_removal(&fx, id, &path));
    assert!(
        fx.manga().join("Example Manga").is_dir(),
        "the user's folder"
    );
}

#[test]
fn a_name_given_to_another_file_during_the_check_is_never_deleted() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("Work")).unwrap();
    let ours = dir.path().join("Work/v01.cbz");
    fs::write(&ours, b"ours").unwrap();
    let theirs = dir.path().join("theirs.cbz");
    fs::write(&theirs, b"theirs").unwrap();
    let deleted = delete_if(dir.path(), Path::new("Work/v01.cbz"), |_, _| {
        // The user moves their file over ours while it is read.
        fs::rename(&theirs, &ours).unwrap();
        true
    })
    .unwrap();
    assert!(!deleted);
    assert_eq!(fs::read(&ours).unwrap(), b"theirs");
}

#[test]
fn a_placed_file_replaced_by_a_link_is_never_followed_nor_deleted() {
    let fx = Fx::new();
    let id = fx.add(
        37,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    // The user moved the file out, times kept, and linked to it.
    let moved = fx.dir.path().join("moved.cbz");
    fs::rename(&path, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &path).unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(moved.exists());
    assert!(
        fs::symlink_metadata(&path).unwrap().is_symlink(),
        "the user's link"
    );
}

/// A moved anime root (Settings → Network, the anime folder) takes the
/// next anime placements, and leaves the manga folder alone.
#[test]
fn a_moved_anime_root_takes_the_next_anime_placements() {
    let fx = Fx::new();
    let manga = fx.placement.roots(domain::library::MediaKind::Manga);
    let shows = fx.dir.path().join("Shows");
    fx.placement.anime_root_moved(&shows.join(".engine"));
    assert_eq!(
        fx.placement.roots(domain::library::MediaKind::Anime),
        Some((shows.clone(), shows.join(".engine")))
    );
    assert_eq!(fx.placement.roots(domain::library::MediaKind::Manga), manga);
}

/// After the service moves the engine root (Settings → Network), new
/// downloads are placed in the folder it sits in, and the downloads
/// placed before stay read against theirs.
#[test]
fn a_moved_root_takes_the_next_placements() {
    let fx = Fx::new();
    let before = fx.add(
        30,
        Some("Example Manga"),
        None,
        &[("v01.cbz", Content::Cbz(1))],
    );
    fx.placement.place(before).unwrap();
    let books = fx.dir.path().join("Books");
    fs::create_dir_all(books.join(".engine")).unwrap();
    fx.placement.root_moved(&books.join(".engine"));
    assert_eq!(fx.placement.downloads_folder(), books);

    let after = fx.add(
        31,
        Some("Example Manga"),
        None,
        &[("v02.cbz", Content::Cbz(1))],
    );
    // The engine writes the new download under the new root.
    let hash = fx.store.download(after).unwrap().unwrap().info_hash;
    fs::rename(
        fx.engine_folder(after),
        books.join(".engine").join(hash.to_string()),
    )
    .unwrap();
    fx.placement.place(after).unwrap();
    let placed = fx.files(after)[0].placed.clone().expect("placed");
    assert!(books.join(&placed.path).is_file(), "in the new folder");
    assert_eq!(
        fx.store.download(after).unwrap().unwrap().library_root,
        Some(books)
    );
    assert_eq!(
        fx.store.download(before).unwrap().unwrap().library_root,
        Some(fx.manga()),
        "the earlier one keeps its folder"
    );
    assert!(fx.placed_path(before, 0).is_file());
}

/// Whether the system has `bsdtar`; a note when it has not.
fn has_bsdtar(fx: &Fx) -> bool {
    let has = fx.repacker.lock().unwrap().is_some();
    if !has {
        eprintln!("skipped: no bsdtar");
    }
    has
}

fn pages_of(path: &Path) -> usize {
    reader::open(path, BookLimits::default())
        .unwrap()
        .pages()
        .len()
}

#[test]
fn rar_files_are_repacked_and_zips_under_their_names_copied() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        60,
        Some("Example Manga"),
        Some(target("60")),
        &[
            ("Example Manga v01.cbr", Content::Rar5(3)),
            ("Example Manga v02.rar", Content::Rar4(2)),
            ("Example Manga v03.cbr", Content::Cbz(2)),
            (
                "Example Manga v04.cbr",
                Content::Bytes(b"not an archive at all"),
            ),
        ],
    );
    let engine: Vec<Vec<u8>> = fx
        .files(id)
        .iter()
        .map(|f| fs::read(fx.engine_folder(id).join(&f.rel_path)).unwrap())
        .collect();
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (3, 1));
    assert_eq!(placed.link, Link::Linked);
    assert_eq!(
        fx.library(),
        [
            "Example Manga/Example Manga v01.cbz",
            "Example Manga/Example Manga v02.cbz",
            "Example Manga/Example Manga v03.cbz",
        ]
    );
    assert_eq!(pages_of(&fx.placed_path(id, 0)), 3);
    assert_eq!(pages_of(&fx.placed_path(id, 1)), 2);
    // The ZIP under another name is the engine's bytes.
    assert_eq!(fs::read(fx.placed_path(id, 2)).unwrap(), engine[2]);
    // The records hold what is there, and the engine's copies are as
    // they were, for seeding.
    for (i, f) in fx.files(id).iter().enumerate().take(3) {
        let placed = f.placed.as_ref().unwrap();
        assert_eq!(
            hash_path(&fx.manga().join(&placed.path)).unwrap(),
            placed.hash
        );
        assert_eq!(
            fs::read(fx.engine_folder(id).join(&f.rel_path)).unwrap(),
            engine[i]
        );
    }
    assert_eq!(fx.files(id)[3].status, FileStatus::Unreadable);
    let work = placed.work.unwrap();
    assert_eq!(fx.store.chapters(work).unwrap().len(), 3);
    // Placing again changes nothing.
    fx.placement.place(id).unwrap();
    assert_eq!(fx.library().len(), 3);
}

#[test]
fn an_archive_with_no_pages_is_unreadable_and_leaves_nothing() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        61,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(0))],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (0, 1));
    let file = &fx.files(id)[0];
    assert_eq!(file.intent, None);
    let folder = fx.manga().join("Example Manga");
    assert!(
        !folder.exists() || fs::read_dir(&folder).unwrap().next().is_none(),
        "no temporary file is left"
    );
}

#[test]
fn without_bsdtar_a_rar_file_waits_and_the_rest_is_placed() {
    let fx = Fx::new();
    let real = fx.repacker.lock().unwrap().take();
    let id = fx.add(
        62,
        Some("Example Manga"),
        None,
        &[
            ("Example Manga v01.cbr", Content::Rar5(2)),
            ("Example Manga v02.cbz", Content::Cbz(1)),
            ("Example Manga v03.cbr", Content::Cbz(1)),
        ],
    );
    assert!(matches!(
        fx.placement.place(id),
        Err(PlaceError::NeedsRepacker)
    ));
    let files = fx.files(id);
    assert_eq!(files[0].status, FileStatus::Pending);
    assert_eq!(files[0].intent, None);
    assert_eq!(files[1].status, FileStatus::Placed);
    assert_eq!(files[2].status, FileStatus::Placed, "a ZIP needs no tool");
    let Some(real) = real else {
        eprintln!("skipped the rest: no bsdtar");
        return;
    };
    *fx.repacker.lock().unwrap() = Some(real);
    fx.placement.place(id).unwrap();
    assert_eq!(fx.files(id)[0].status, FileStatus::Placed);
    assert_eq!(pages_of(&fx.placed_path(id, 0)), 2);
}

#[test]
fn a_repacked_file_renamed_before_a_crash_is_confirmed() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        63,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    // A first run placed it; then the record was lost as a crash right
    // after the rename would leave it.
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    let bytes = fs::read(&path).unwrap();
    let other = fx.add(
        64,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    fs::remove_file(&path).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01 (2).cbz");
    fx.store
        .download_set_library_root(other, &fx.manga())
        .unwrap();
    fx.store
        .download_intend_placement(other, 0, intent)
        .unwrap();
    // Same pages, so repacking gives the same bytes.
    fs::write(fx.manga().join(intent), &bytes).unwrap();
    let part = fx.manga().join("Example Manga").join(part_name(other, 0));
    fs::write(&part, b"half a book").unwrap();
    fx.placement.place(other).unwrap();
    let file = &fx.files(other)[0];
    assert_eq!(file.placed.as_ref().unwrap().path, intent, "no second name");
    assert!(!part.exists());
}

#[test]
fn an_intent_over_another_cbz_is_dropped_and_the_file_left() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        65,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    let users = cbz(2, 99);
    fs::write(fx.manga().join(intent), &users).unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(fx.manga().join(intent)).unwrap(), users);
    assert_eq!(
        fx.files(id)[0].placed.as_ref().unwrap().path,
        Path::new("Example Manga/Example Manga v01 (2).cbz")
    );
}

#[test]
fn removal_deletes_a_repacked_file_still_as_placed_only() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        66,
        Some("Example Manga"),
        None,
        &[
            ("Example Manga v01.cbr", Content::Rar5(2)),
            ("Example Manga v02.cbr", Content::Rar4(2)),
        ],
    );
    fx.placement.place(id).unwrap();
    let (gone, kept) = (fx.placed_path(id, 0), fx.placed_path(id, 1));
    fs::OpenOptions::new()
        .append(true)
        .open(&kept)
        .unwrap()
        .write_all(b"!")
        .unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert!(!gone.exists(), "a repacked file has its own size");
    assert!(kept.exists(), "an edited one is the user's");
}

#[test]
fn removal_deletes_an_intent_only_repacked_file_that_is_ours() {
    let fx = Fx::new();
    if !has_bsdtar(&fx) {
        return;
    }
    let id = fx.add(
        67,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    fx.placement.place(id).unwrap();
    let path = fx.placed_path(id, 0);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let other = fx.add(
        68,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    fx.store
        .download_set_library_root(other, &fx.manga())
        .unwrap();
    let ours = Path::new("Example Manga/Example Manga v01 (2).cbz");
    fx.store.download_intend_placement(other, 0, ours).unwrap();
    fs::write(fx.manga().join(ours), &bytes).unwrap();
    let download = fx.removed(other);
    assert!(fx.placement.delete(&download));
    assert!(!fx.manga().join(ours).exists());
}

/// A repacker whose tool is a stub that notes each run in `runs` and
/// fails; `None` when the temporary folder is not safe for a stub.
fn counting_repacker(dir: &Path, runs: &Path) -> Option<Arc<Repacker>> {
    let program = repack_tests::stub(dir, &format!("echo run >> '{}'; exit 3", runs.display()));
    let Ok(tool) = repack::Tool::unsandboxed(&program) else {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return None;
    };
    Some(Arc::new(Repacker::new(tool, repack::Limits::default())))
}

fn runs(path: &Path) -> usize {
    fs::read_to_string(path).map_or(0, |s| s.lines().count())
}

#[test]
fn a_crash_during_a_repack_does_not_repack_twice() {
    let fx = Fx::new();
    let dir = repack_tests::stub_dir();
    let counted = dir.path().join("runs");
    let Some(repacker) = counting_repacker(dir.path(), &counted) else {
        return;
    };
    *fx.repacker.lock().unwrap() = Some(repacker);
    let id = fx.add(
        69,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    // A crash during the repack: the intent and a temporary file, and
    // nothing at the intended name.
    fx.store.download_set_library_root(id, &fx.manga()).unwrap();
    fs::create_dir(fx.manga().join("Example Manga")).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    let part = fx.manga().join("Example Manga").join(part_name(id, 0));
    fs::write(&part, b"half a book").unwrap();
    let _ = fx.placement.place(id);
    assert_eq!(runs(&counted), 1, "only the placement itself runs the tool");
    assert!(!part.exists());
    assert_eq!(fx.files(id)[0].status, FileStatus::Unreadable);
}

#[test]
fn removal_of_an_intent_with_no_file_does_not_repack() {
    let fx = Fx::new();
    let dir = repack_tests::stub_dir();
    let counted = dir.path().join("runs");
    let Some(repacker) = counting_repacker(dir.path(), &counted) else {
        return;
    };
    *fx.repacker.lock().unwrap() = Some(repacker);
    let id = fx.add(
        70,
        Some("Example Manga"),
        None,
        &[("Example Manga v01.cbr", Content::Rar5(2))],
    );
    fx.store.download_set_library_root(id, &fx.manga()).unwrap();
    let intent = Path::new("Example Manga/Example Manga v01.cbz");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    let download = fx.removed(id);
    fx.placement.delete(&download);
    assert_eq!(runs(&counted), 0);
}
