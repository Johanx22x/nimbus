// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Repacking, on archives built here at run time. No free tool writes
//! RAR, so the RAR archives are built byte by byte from the public format
//! descriptions (RAR 4 and RAR 5), with stored (uncompressed) entries
//! only; 7z and tar archives are written by `bsdtar` itself. Pages are
//! the generated test pages; names are fictional. Tests that need
//! `bsdtar` say so and pass without it.

use std::fs;
use std::io::{Cursor, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use reader::{ArchiveSource, BookLimits, PageSource as _};

use super::tar::Stream;
use super::*;

/// CRC-32 (IEEE), as both RAR versions use.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn crc16(data: &[u8]) -> [u8; 2] {
    u16::try_from(crc32(data) & 0xffff).unwrap().to_le_bytes()
}

/// A RAR 4 archive of `entries`, each stored as it is, from a Unix host.
pub(crate) fn rar4(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"Rar!\x1a\x07\x00".to_vec();
    // Main header: type 0x73, no flags, 13 bytes, reserved fields zero.
    let mut main = vec![0x73, 0, 0, 13, 0];
    main.extend_from_slice(&[0; 6]);
    out.extend_from_slice(&crc16(&main));
    out.extend_from_slice(&main);
    for (name, data) in entries {
        let name = name.as_bytes();
        let size = u32::try_from(data.len()).unwrap();
        let head_size = u16::try_from(32 + name.len()).unwrap();
        let mut h = vec![0x74];
        h.extend_from_slice(&0x8000u16.to_le_bytes()); // data follows
        h.extend_from_slice(&head_size.to_le_bytes());
        h.extend_from_slice(&size.to_le_bytes()); // packed
        h.extend_from_slice(&size.to_le_bytes()); // unpacked
        h.push(3); // Unix
        h.extend_from_slice(&crc32(data).to_le_bytes());
        h.extend_from_slice(&0x5821_0000u32.to_le_bytes()); // a DOS time
        h.push(20); // version needed: 2.0
        h.push(0x30); // stored
        h.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        h.extend_from_slice(&0o100_644u32.to_le_bytes());
        h.extend_from_slice(name);
        out.extend_from_slice(&crc16(&h));
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
    }
    let end = [0x7b, 0, 0, 7, 0];
    out.extend_from_slice(&crc16(&end));
    out.extend_from_slice(&end);
    out
}

fn vint(mut x: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = u8::try_from(x & 0x7f).unwrap();
        x >>= 7;
        if x == 0 {
            out.push(low);
            return out;
        }
        out.push(low | 0x80);
    }
}

fn rar5_header(fields: &[u8]) -> Vec<u8> {
    let mut sized = vint(fields.len() as u64);
    sized.extend_from_slice(fields);
    let mut out = crc32(&sized).to_le_bytes().to_vec();
    out.extend_from_slice(&sized);
    out
}

/// A RAR 5 archive of `entries`, each stored as it is, from a Unix host.
pub(crate) fn rar5(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    // Main header: type 1, no header flags, no archive flags.
    out.extend(rar5_header(&[1, 0, 0]));
    for (name, data) in entries {
        let size = data.len() as u64;
        let mut f = Vec::new();
        f.extend(vint(2)); // file header
        f.extend(vint(2)); // a data area follows
        f.extend(vint(size));
        f.extend(vint(4)); // the data CRC is present
        f.extend(vint(size)); // unpacked
        f.extend(vint(0o100_644)); // attributes
        f.extend_from_slice(&crc32(data).to_le_bytes());
        f.extend(vint(0)); // version 0, not solid, stored
        f.extend(vint(1)); // Unix
        f.extend(vint(name.len() as u64));
        f.extend_from_slice(name.as_bytes());
        out.extend(rar5_header(&f));
        out.extend_from_slice(data);
    }
    out.extend(rar5_header(&[5, 0, 0]));
    out
}

pub(crate) fn page(i: usize) -> Vec<u8> {
    crate::cbz::page_png(i, 12 + u32::try_from(i).unwrap(), 18)
}

/// The system's `bsdtar` without a sandbox, or `None` (and a note) when
/// there is none.
pub(crate) fn bsdtar() -> Option<Tool> {
    match Tool::unsandboxed(Path::new("/usr/bin/bsdtar")) {
        Ok(tool) => Some(tool),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

fn sandboxed() -> Option<Tool> {
    let tool = bsdtar()?;
    match Tool::sandboxed(&tool.program, Path::new("/usr/bin/bwrap")) {
        Ok(tool) => Some(tool),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

fn never() -> bool {
    false
}

fn repack_to_vec(repacker: &Repacker, archive: &Path) -> Result<(Vec<u8>, Repacked), RepackError> {
    let mut out = Vec::new();
    let done = repacker.repack(archive, &mut out, &never)?;
    Ok((out, done))
}

fn page_names(cbz: Vec<u8>) -> Vec<String> {
    let book = ArchiveSource::from_reader(Box::new(Cursor::new(cbz)), BookLimits::default())
        .expect("the repacked book opens");
    book.pages().iter().map(|p| p.name.to_string()).collect()
}

/// Pages out of order, in a folder, with a text file, a hidden file and
/// a nested archive among them.
fn mixed_entries() -> Vec<(String, Vec<u8>)> {
    vec![
        ("Example Manga/p10.png".into(), page(10)),
        ("Example Manga/p2.png".into(), page(2)),
        ("notes.txt".into(), b"read me".to_vec()),
        (".hidden.png".into(), page(7)),
        ("extra.zip".into(), b"PK\x03\x04 a nested archive".to_vec()),
        ("Example Manga/p1.png".into(), page(1)),
        ("../outside.png".into(), page(9)),
    ]
}

fn write_fixture(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn as_refs(entries: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    entries
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect()
}

#[test]
fn formats_are_told_by_their_first_bytes() {
    assert_eq!(sniff_bytes(b"PK\x03\x04rest"), Format::Zip);
    assert_eq!(sniff_bytes(&rar4(&[])), Format::Rar);
    assert_eq!(sniff_bytes(&rar5(&[])), Format::Rar);
    assert_eq!(sniff_bytes(b"7z\xbc\xaf\x27\x1c\x00\x04"), Format::SevenZip);
    let mut tar = vec![0; 512];
    tar[257..262].copy_from_slice(b"ustar");
    assert_eq!(sniff_bytes(&tar), Format::Tar);
    assert_eq!(sniff_bytes(b"Rar!"), Format::Other);
    assert_eq!(sniff_bytes(b""), Format::Other);
    assert!(Format::Rar.repacked() && Format::SevenZip.repacked() && Format::Tar.repacked());
    assert!(!Format::Zip.repacked() && !Format::Other.repacked());
}

#[test]
fn images_are_told_by_their_first_bytes() {
    assert_eq!(Image::sniff(&page(1)), Some(Image::Png));
    assert_eq!(Image::sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some(Image::Jpeg));
    assert_eq!(Image::sniff(b"GIF89a.."), Some(Image::Gif));
    assert_eq!(Image::sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some(Image::Webp));
    assert_eq!(Image::sniff(b"RIFF\0\0\0\0WAVE"), None);
    assert_eq!(Image::sniff(b"PK\x03\x04"), None);
}

#[test]
fn names_that_climb_or_hide_are_left_out() {
    assert!(usable_name(b"Example/001.png"));
    assert!(usable_name(b"./001.png"));
    assert!(!usable_name(b"../001.png"));
    assert!(!usable_name(b"a/../../001.png"));
    assert!(!usable_name(b"/abs/001.png"));
    assert!(!usable_name(b"\\abs\\001.png"));
    assert!(!usable_name(b"a\0b/001.png"));
    assert!(!usable_name(b"a\\..\\001.png"));
    assert!(!usable_name(b".hidden.png"));
    assert!(!usable_name(b"__MACOSX/001.png"));
}

/// A ustar header for `name` of `size` bytes and type `kind`.
fn header(name: &[u8], size: u64, kind: u8) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name);
    h[100..108].copy_from_slice(b"0000644\0");
    h[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    h[156] = kind;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

fn tar_of(entries: &[(&[u8], &[u8], u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data, kind) in entries {
        out.extend_from_slice(&header(name, data.len() as u64, *kind));
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0; 1024]);
    out
}

fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    // The length counts itself, so try until it fits.
    let body = key.len() + value.len() + 3;
    let mut len = body + 1;
    while len != body + len.to_string().len() {
        len = body + len.to_string().len();
    }
    let mut out = format!("{len} {key}=").into_bytes();
    out.extend_from_slice(value);
    out.push(b'\n');
    out
}

fn entries(bytes: &[u8], limits: &Limits) -> Result<Vec<(Vec<u8>, u64, bool)>, RepackError> {
    let mut stream = Stream::new(bytes, limits);
    let mut out = Vec::new();
    while let Some(e) = stream.next_entry()? {
        out.push((e.name, e.size, e.regular));
    }
    Ok(out)
}

#[test]
fn the_stream_reader_reads_ustar_and_pax_headers() {
    let long = vec![b'n'; 300];
    let pax = pax_record("path", &long);
    let bytes = tar_of(&[
        (b"dir/", b"", b'5'),
        (b"a.png", b"abc", b'0'),
        (b"PaxHeader", &pax, b'x'),
        (b"short", b"12345", b'0'),
        (b"link", b"", b'2'),
    ]);
    let got = entries(&bytes, &Limits::default()).unwrap();
    assert_eq!(
        got,
        vec![
            (b"dir/".to_vec(), 0, false),
            (b"a.png".to_vec(), 3, true),
            (long, 5, true),
            (b"link".to_vec(), 0, false),
        ]
    );
}

#[test]
fn the_stream_reader_holds_every_bound() {
    let limits = Limits {
        max_entries: 2,
        max_name: 8,
        max_entry_size: 10,
        max_total: 15,
        ..Limits::default()
    };
    let three = tar_of(&[(b"a", b"", b'0'), (b"b", b"", b'0'), (b"c", b"", b'0')]);
    assert_eq!(entries(&three, &limits), Err(RepackError::TooManyEntries));
    let long = tar_of(&[(b"123456789", b"", b'0')]);
    assert_eq!(entries(&long, &limits), Err(RepackError::NameTooLong));
    let big = tar_of(&[(b"a", &[1; 11], b'0')]);
    assert_eq!(entries(&big, &limits), Err(RepackError::EntryTooLarge));
    let total = tar_of(&[(b"a", &[1; 8], b'0'), (b"b", &[1; 8], b'0')]);
    assert_eq!(entries(&total, &limits), Err(RepackError::TooLarge));
    let pax = pax_record("path", &[b'n'; 9]);
    let pax_long = tar_of(&[(b"x", &pax, b'x'), (b"a", b"", b'0')]);
    assert_eq!(entries(&pax_long, &limits), Err(RepackError::NameTooLong));
    // Each bound itself is allowed.
    let at_bounds = tar_of(&[(b"12345678", &[1; 10], b'0'), (b"b", &[1; 5], b'0')]);
    assert_eq!(
        entries(&at_bounds, &limits),
        Ok(vec![
            (b"12345678".to_vec(), 10, true),
            (b"b".to_vec(), 5, true)
        ])
    );
}

/// A reader that fails once, with `kind`, when it reaches byte `at`.
struct Hiccup {
    data: Cursor<Vec<u8>>,
    at: u64,
    kind: io::ErrorKind,
    done: bool,
}

impl io::Read for Hiccup {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pos = self.data.position();
        if !self.done && pos >= self.at {
            self.done = true;
            return Err(self.kind.into());
        }
        let most = if self.done {
            buf.len()
        } else {
            usize::try_from(self.at - pos).unwrap().min(buf.len())
        };
        io::Read::read(&mut self.data, &mut buf[..most])
    }
}

/// The data of the one entry of the stream `r` gives.
fn only_data(r: impl io::Read) -> Result<Vec<u8>, RepackError> {
    let mut stream = Stream::new(r, &Limits::default());
    stream.next_entry()?.unwrap();
    let mut head = [0; 12];
    let got = stream.read_head(&mut head)?;
    let mut out = head[..got].to_vec();
    stream.copy_data(&mut out)?;
    assert_eq!(stream.next_entry()?, None);
    Ok(out)
}

#[test]
fn the_stream_reader_retries_an_interrupted_read_and_refuses_a_failed_one() {
    let data: Vec<u8> = (0..2000u32).map(|i| (i % 251) as u8).collect();
    let bytes = tar_of(&[(b"a.png", &data, b'0')]);
    // In the header, in the head of the data, in the rest of it.
    for at in [100, 512 + 4, 512 + 1500] {
        let hiccup = |kind| Hiccup {
            data: Cursor::new(bytes.clone()),
            at,
            kind,
            done: false,
        };
        assert_eq!(
            only_data(hiccup(io::ErrorKind::Interrupted)).as_ref(),
            Ok(&data),
            "{at}"
        );
        assert_eq!(
            only_data(hiccup(io::ErrorKind::Other)),
            Err(RepackError::Malformed),
            "{at}"
        );
    }
}

/// Pax data of exactly `total` bytes: one record no one reads.
fn pax_of_size(total: usize) -> Vec<u8> {
    let mut n = total - 16;
    loop {
        let data = pax_record("comment", &vec![b'c'; n]);
        match data.len().cmp(&total) {
            std::cmp::Ordering::Equal => return data,
            std::cmp::Ordering::Less => n += 1,
            std::cmp::Ordering::Greater => n -= 1,
        }
    }
}

#[test]
fn extended_headers_are_bounded_and_not_counted_as_entries() {
    let limits = Limits {
        max_entries: 2,
        ..Limits::default()
    };
    let most = pax_of_size(64 * 1024);
    let small = pax_record("comment", b"x");
    let bytes = tar_of(&[
        (b"PaxHeader", &most, b'x'),
        (b"a.png", b"", b'0'),
        (b"GlobalHead", &most, b'g'),
        (b"GlobalHead", &small, b'g'),
        (b"PaxHeader", &small, b'x'),
        (b"b.png", b"", b'0'),
    ]);
    assert_eq!(
        entries(&bytes, &limits),
        Ok(vec![
            (b"a.png".to_vec(), 0, true),
            (b"b.png".to_vec(), 0, true)
        ])
    );
    let over = pax_of_size(64 * 1024 + 1);
    let pax = tar_of(&[(b"PaxHeader", &over, b'x'), (b"a.png", b"", b'0')]);
    assert_eq!(entries(&pax, &limits), Err(RepackError::NameTooLong));
    let global = tar_of(&[(b"GlobalHead", &over, b'g'), (b"a.png", b"", b'0')]);
    assert_eq!(entries(&global, &limits), Err(RepackError::Malformed));
}

#[test]
fn the_stream_reader_refuses_damage() {
    let mut bytes = tar_of(&[(b"a.png", b"abc", b'0')]);
    bytes[0] = b'b'; // the checksum no longer holds
    assert_eq!(
        entries(&bytes, &Limits::default()),
        Err(RepackError::Malformed)
    );
    let cut = tar_of(&[(b"a.png", &[7; 600], b'0')]);
    assert_eq!(
        entries(&cut[..700], &Limits::default()),
        Err(RepackError::Malformed)
    );
    let bad_pax = tar_of(&[(b"x", b"99 path=a\n", b'x'), (b"a", b"", b'0')]);
    assert_eq!(
        entries(&bad_pax, &Limits::default()),
        Err(RepackError::Malformed)
    );
    assert_eq!(entries(&[], &Limits::default()), Ok(vec![]));
}

fn check_mixed(tool: Tool, archive: &[u8], name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_fixture(dir.path(), name, archive);
    let repacker = Repacker::new(tool, Limits::default());
    let (cbz, done) = repack_to_vec(&repacker, &path).unwrap();
    assert_eq!(done.pages, 3);
    assert_eq!(done.size, cbz.len() as u64);
    assert_eq!(
        done.hash,
        ContentHash::from_bytes(Sha256::digest(&cbz).into())
    );
    // Natural order of the original names, under our own names.
    assert_eq!(page_names(cbz.clone()), ["001.png", "002.png", "003.png"]);
    let book =
        ArchiveSource::from_reader(Box::new(Cursor::new(cbz)), BookLimits::default()).unwrap();
    assert_eq!(book.read_page(0).unwrap(), page(1));
    assert_eq!(book.read_page(1).unwrap(), page(2));
    assert_eq!(book.read_page(2).unwrap(), page(10));
    // The same archive gives the same bytes.
    let (again, _) = repack_to_vec(&repacker, &path).unwrap();
    assert_eq!(
        ContentHash::from_bytes(Sha256::digest(&again).into()),
        done.hash
    );
}

#[test]
fn a_rar4_archive_is_repacked_in_reading_order() {
    let Some(tool) = bsdtar() else { return };
    check_mixed(
        tool,
        &rar4(&as_refs(&mixed_entries())),
        "Example Manga v01.cbr",
    );
}

#[test]
fn a_rar5_archive_is_repacked_in_reading_order() {
    let Some(tool) = bsdtar() else { return };
    check_mixed(
        tool,
        &rar5(&as_refs(&mixed_entries())),
        "Example Manga v01.rar",
    );
}

#[test]
fn repacking_works_in_the_sandbox() {
    let Some(tool) = sandboxed() else { return };
    assert!(tool.is_sandboxed());
    check_mixed(
        tool,
        &rar5(&as_refs(&mixed_entries())),
        "Example Manga v01.cbr",
    );
}

/// Writes `entries` in a folder and has `bsdtar` archive them as `format`.
fn bsdtar_archive(dir: &Path, format: &str, entries: &[(String, Vec<u8>)]) -> PathBuf {
    let src = dir.join("src");
    for (name, data) in entries {
        if name.starts_with("..") {
            continue;
        }
        let path = src.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    let out = dir.join(format!("Example Manga v01.{format}"));
    let status = Command::new("/usr/bin/bsdtar")
        .arg("-c")
        .arg("-f")
        .arg(&out)
        .args(["--format", format, "-C"])
        .arg(&src)
        .arg(".")
        .status()
        .unwrap();
    assert!(status.success());
    out
}

#[test]
fn seven_zip_and_tar_archives_are_repacked_too() {
    let Some(tool) = bsdtar() else { return };
    for format in ["7zip", "ustar"] {
        let dir = tempfile::tempdir().unwrap();
        let path = bsdtar_archive(dir.path(), format, &mixed_entries());
        let repacker = Repacker::new(tool.clone(), Limits::default());
        let (cbz, done) = repack_to_vec(&repacker, &path).unwrap();
        assert_eq!(done.pages, 3, "{format}");
        assert_eq!(page_names(cbz), ["001.png", "002.png", "003.png"]);
    }
}

#[test]
fn an_archive_without_pages_is_refused() {
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let nested = rar5(&[("inner.png", &page(1))]);
    let path = write_fixture(
        dir.path(),
        "a.cbr",
        &rar4(&[("notes.txt", b"read me"), ("inner.cbr", &nested)]),
    );
    let repacker = Repacker::new(tool, Limits::default());
    assert_eq!(
        repack_to_vec(&repacker, &path).map(|_| ()),
        Err(RepackError::NoPages)
    );
}

#[test]
fn too_many_entries_or_too_large_an_entry_refuse_the_archive() {
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let pages: Vec<(String, Vec<u8>)> = (0..6).map(|i| (format!("{i}.png"), page(i))).collect();
    let path = write_fixture(dir.path(), "a.cbr", &rar5(&as_refs(&pages)));
    let few = Repacker::new(
        tool.clone(),
        Limits {
            max_entries: 5,
            ..Limits::default()
        },
    );
    assert_eq!(
        repack_to_vec(&few, &path).map(|_| ()),
        Err(RepackError::TooManyEntries)
    );
    let small = Repacker::new(
        tool,
        Limits {
            max_entry_size: 64,
            ..Limits::default()
        },
    );
    assert_eq!(
        repack_to_vec(&small, &path).map(|_| ()),
        Err(RepackError::EntryTooLarge)
    );
}

#[test]
fn a_damaged_archive_is_refused() {
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = rar5(&[("1.png", &page(1))]);
    let n = bytes.len();
    bytes.truncate(n - 20);
    let path = write_fixture(dir.path(), "a.cbr", &bytes);
    let repacker = Repacker::new(tool, Limits::default());
    assert!(repack_to_vec(&repacker, &path).is_err());
}

#[test]
fn a_cancel_stops_the_run() {
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let path = write_fixture(dir.path(), "a.cbr", &rar5(&[("1.png", &page(1))]));
    let repacker = Repacker::new(tool, Limits::default());
    let mut out = Vec::new();
    assert_eq!(
        repacker.repack(&path, &mut out, &|| true).map(|_| ()),
        Err(RepackError::Cancelled)
    );
}

/// A stand-in for `bsdtar` in its own folder: a shell script.
pub(crate) fn stub(dir: &Path, script: &str) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let path = bin.join("bsdtar");
    let mut file = fs::File::create(&path).unwrap();
    writeln!(file, "#!/bin/sh\n{script}").unwrap();
    drop(file);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A folder for stubs whose parents others cannot write: the system
/// temporary folder may be shared.
pub(crate) fn stub_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[test]
fn a_tool_that_hangs_is_killed_at_the_deadline() {
    let dir = stub_dir();
    let program = stub(dir.path(), "exec sleep 30");
    let Ok(tool) = Tool::unsandboxed(&program) else {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return;
    };
    let archive = write_fixture(dir.path(), "a.cbr", &rar5(&[]));
    let repacker = Repacker::new(
        tool,
        Limits {
            timeout: Duration::from_millis(300),
            ..Limits::default()
        },
    );
    let started = Instant::now();
    assert_eq!(
        repack_to_vec(&repacker, &archive).map(|_| ()),
        Err(RepackError::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_tool_that_writes_nonsense_or_fails_is_refused() {
    for (script, want) in [
        ("echo nonsense; exit 0", RepackError::Malformed),
        ("exit 3", RepackError::ToolFailed),
    ] {
        let dir = stub_dir();
        let program = stub(dir.path(), script);
        let Ok(tool) = Tool::unsandboxed(&program) else {
            eprintln!("skipped: the temporary folder is not safe for a stub");
            return;
        };
        let archive = write_fixture(dir.path(), "a.cbr", &rar5(&[]));
        let repacker = Repacker::new(tool, Limits::default());
        assert_eq!(repack_to_vec(&repacker, &archive).map(|_| ()), Err(want));
    }
}

#[test]
fn the_tool_gets_no_environment_and_an_argument_list() {
    let dir = stub_dir();
    let seen = dir.path().join("seen");
    let program = stub(
        dir.path(),
        &format!(
            "env > '{0}'; for a in \"$@\"; do echo \"[$a]\" >> '{0}'; done; exit 1",
            seen.display()
        ),
    );
    let Ok(tool) = Tool::unsandboxed(&program) else {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return;
    };
    let archive = write_fixture(dir.path(), "x; rm -rf ~ $(id).cbr", &rar5(&[]));
    let repacker = Repacker::new(tool, Limits::default());
    let _ = repack_to_vec(&repacker, &archive);
    let seen = fs::read_to_string(seen).unwrap();
    assert!(!seen.contains("HOME="), "{seen}");
    assert!(seen.contains("LC_ALL=C.UTF-8"), "{seen}");
    assert!(
        seen.contains("[-c]\n[-f]\n[-]\n[--format]\n[pax]\n"),
        "{seen}"
    );
    assert!(
        seen.contains(&format!("[@{}]", archive.display())),
        "{seen}"
    );
}

#[test]
fn a_missing_or_writable_tool_is_refused() {
    assert_eq!(
        Tool::unsandboxed(Path::new("/nonexistent/bin/bsdtar")),
        Err(ToolError::Missing)
    );
    assert_eq!(
        Tool::unsandboxed(Path::new("bin/bsdtar")),
        Err(ToolError::Unsafe)
    );
    let dir = stub_dir();
    let program = stub(dir.path(), "exit 0");
    if Tool::unsandboxed(&program).is_err() {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return;
    }
    fs::set_permissions(&program, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(Tool::unsandboxed(&program), Err(ToolError::Unsafe));
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let bin = program.parent().unwrap();
    fs::set_permissions(bin, fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(Tool::unsandboxed(&program), Err(ToolError::Unsafe));
    // Sticky does not help the tool's own folder.
    fs::set_permissions(bin, fs::Permissions::from_mode(0o1777)).unwrap();
    assert_eq!(Tool::unsandboxed(&program), Err(ToolError::Unsafe));
    fs::set_permissions(bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(Tool::unsandboxed(&program), Err(ToolError::NotExecutable));
}

#[test]
fn a_sandbox_that_cannot_run_is_reported() {
    let Some(tool) = bsdtar() else { return };
    let dir = stub_dir();
    let broken = stub(dir.path(), "exit 1");
    assert_eq!(
        Tool::sandboxed(&tool.program, &broken),
        Err(ToolError::SandboxFailed)
    );
}

#[test]
fn a_sandbox_check_that_never_ends_is_killed() {
    let Some(tool) = bsdtar() else { return };
    let dir = stub_dir();
    // Holds its output open and would exit cleanly, but much too late.
    let hanging = stub(dir.path(), "exec sleep 30");
    let started = Instant::now();
    assert_eq!(
        Tool::sandboxed_within(&tool.program, &hanging, Duration::from_millis(300)),
        Err(ToolError::SandboxFailed)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn the_sandbox_sees_only_the_system_and_the_archive() {
    let Some(tool) = sandboxed() else { return };
    // A shell in the same sandbox, in place of the tool.
    let shell = Tool {
        program: PathBuf::from("/usr/bin/sh"),
        sandbox: tool.sandbox.clone(),
    };
    let dir = tempfile::tempdir().unwrap();
    let archive = write_fixture(dir.path(), "a.cbr", b"archive");
    let other = write_fixture(dir.path(), "other.cbr", b"other");
    let home = std::env::var_os("HOME").unwrap_or_default();
    let script = format!(
        "cat /archive; test -e '{}' && echo saw-other; test -e '{}' && echo saw-home; \
         touch /x && echo saw-writable-root; ls /",
        other.display(),
        home.to_string_lossy()
    );
    let out = shell
        .wrapped(Some(&archive), &["-c".into(), script.into()])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("archive"), "{text}");
    assert!(!text.contains("saw-"), "{text}");
    assert!(
        !text
            .lines()
            .any(|l| l == "home" || l == "tmp" || l == "var"),
        "{text}"
    );
}

#[test]
fn errors_say_what_happened() {
    assert_eq!(
        RepackError::Timeout.to_string(),
        "the archive tool took too long"
    );
    assert_eq!(
        RepackError::Write(io::ErrorKind::StorageFull).to_string(),
        format!(
            "cannot write the repacked book: {}",
            io::ErrorKind::StorageFull
        )
    );
}

#[test]
fn a_run_cancelled_before_it_starts_never_starts_the_tool() {
    let dir = stub_dir();
    let started = dir.path().join("started");
    let program = stub(
        dir.path(),
        &format!("touch '{}'; exit 1", started.display()),
    );
    let Ok(tool) = Tool::unsandboxed(&program) else {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return;
    };
    let archive = write_fixture(dir.path(), "a.cbr", &rar5(&[]));
    let repacker = Repacker::new(tool, Limits::default());
    assert_eq!(
        repacker.repack(&archive, Vec::new(), &|| true).map(|_| ()),
        Err(RepackError::Cancelled)
    );
    assert!(!started.exists());
}

#[test]
fn a_tool_whose_output_ended_has_a_grace_to_exit() {
    for (script, want) in [
        // Exits a little after closing its output: waited for.
        ("exec >&-; sleep 1; exit 0", RepackError::NoPages),
        // Never exits: killed once the grace is over.
        ("exec >&-; exec sleep 30", RepackError::ToolFailed),
    ] {
        let dir = stub_dir();
        let program = stub(dir.path(), script);
        let Ok(tool) = Tool::unsandboxed(&program) else {
            eprintln!("skipped: the temporary folder is not safe for a stub");
            return;
        };
        let archive = write_fixture(dir.path(), "a.cbr", &rar5(&[]));
        let repacker = Repacker::new(tool, Limits::default());
        let started = Instant::now();
        assert_eq!(
            repack_to_vec(&repacker, &archive).map(|_| ()),
            Err(want),
            "{script}"
        );
        assert!(started.elapsed() < Duration::from_secs(20), "{script}");
    }
}

/// A stub that writes `first` on its first run and `second` after.
fn two_streams(dir: &Path, first: &[u8], second: &[u8]) -> Option<Tool> {
    let (a, b, ran) = (dir.join("a.tar"), dir.join("b.tar"), dir.join("ran"));
    fs::write(&a, first).unwrap();
    fs::write(&b, second).unwrap();
    let program = stub(
        dir,
        &format!(
            "if [ -e '{ran}' ]; then cat '{b}'; else touch '{ran}'; cat '{a}'; fi",
            ran = ran.display(),
            a = a.display(),
            b = b.display()
        ),
    );
    let tool = Tool::unsandboxed(&program).ok();
    if tool.is_none() {
        eprintln!("skipped: the temporary folder is not safe for a stub");
    }
    tool
}

#[test]
fn a_second_run_that_sees_other_entries_is_refused() {
    let one = page(1);
    let text: &[u8] = b"Example Manga";
    let first = tar_of(&[(b"1.png", &one, b'0'), (b"notes.txt", text, b'0')]);
    let renamed = tar_of(&[(b"9.png", &one, b'0'), (b"notes.txt", text, b'0')]);
    let mut longer = one.clone();
    longer.push(0);
    let resized = tar_of(&[(b"1.png", &longer, b'0'), (b"notes.txt", text, b'0')]);
    let shorter = tar_of(&[(b"1.png", &one, b'0')]);
    for (name, second) in [
        ("renamed", renamed),
        ("resized", resized),
        ("an entry fewer", shorter),
    ] {
        let dir = stub_dir();
        let Some(tool) = two_streams(dir.path(), &first, &second) else {
            return;
        };
        let archive = write_fixture(dir.path(), "a.cbt", b"unused");
        let repacker = Repacker::new(tool, Limits::default());
        assert_eq!(
            repack_to_vec(&repacker, &archive).map(|_| ()),
            Err(RepackError::Changed),
            "{name}"
        );
    }
    // The same stream twice is repacked.
    let dir = stub_dir();
    let Some(tool) = two_streams(dir.path(), &first, &first) else {
        return;
    };
    let archive = write_fixture(dir.path(), "a.cbt", b"unused");
    let repacker = Repacker::new(tool, Limits::default());
    assert_eq!(repack_to_vec(&repacker, &archive).unwrap().1.pages, 1);
}

#[test]
fn what_follows_the_end_may_only_be_a_little_padding() {
    let with = |extra: &[u8]| {
        let mut bytes = tar_of(&[(b"a.png", b"x", b'0')]);
        bytes.extend_from_slice(extra);
        bytes
    };
    let drained = |reader: Box<dyn io::Read>| {
        let mut stream = Stream::new(reader, &Limits::default());
        while stream.next_entry().unwrap().is_some() {}
        stream.drain(2048)
    };
    let plain = |bytes: Vec<u8>| -> Box<dyn io::Read> { Box::new(Cursor::new(bytes)) };
    // The second zero block and a little more are padding.
    assert!(drained(plain(with(&[0; 1000]))));
    assert!(!drained(plain(with(&[0; 2000]))), "too much");
    assert!(!drained(plain(with(&[0, 0, 1]))), "not zeros");
    let near_end = |kind| -> Box<dyn io::Read> {
        let bytes = with(&[0; 1000]);
        Box::new(Hiccup {
            at: bytes.len() as u64 - 10,
            data: Cursor::new(bytes),
            kind,
            done: false,
        })
    };
    assert!(drained(near_end(io::ErrorKind::Interrupted)));
    assert!(!drained(near_end(io::ErrorKind::Other)));
}

/// A writer whose disk is always full.
struct Full;

impl Write for Full {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::StorageFull.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_write_that_fails_says_why() {
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let path = write_fixture(dir.path(), "a.cbr", &rar5(&[("1.png", &page(1))]));
    let repacker = Repacker::new(tool, Limits::default());
    assert_eq!(
        repacker.repack(&path, Full, &never).map(|_| ()),
        Err(RepackError::Write(io::ErrorKind::StorageFull))
    );
}

/// `header`, with `bytes` written at `at` and its checksum made again.
fn patched(mut h: [u8; 512], at: usize, bytes: &[u8]) -> [u8; 512] {
    h[at..at + bytes.len()].copy_from_slice(bytes);
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

/// The entries of a stream of one header `h` and `size` bytes of data.
fn entries_of(h: &[u8; 512], size: usize) -> Result<Vec<(Vec<u8>, u64, bool)>, RepackError> {
    let mut bytes = h.to_vec();
    bytes.resize(512 + size.div_ceil(512) * 512, 7);
    bytes.extend_from_slice(&[0; 1024]);
    entries(&bytes, &Limits::default())
}

#[test]
fn sizes_are_read_in_octal_or_base_256() {
    let base = header(b"a.png", 0, b'0');
    let size = |field: &[u8; 12]| entries_of(&patched(base, 124, field), 10);
    // Leading spaces, then digits up to a space or a zero byte.
    assert_eq!(size(b"  12 3456789").unwrap()[0].1, 10);
    assert_eq!(size(b"00000000012\0").unwrap()[0].1, 10);
    // Base 256: a first byte of 0x80, then the number.
    let mut big = [0u8; 12];
    big[0] = 0x80;
    big[11] = 10;
    assert_eq!(size(&big).unwrap()[0].1, 10);
    // Negative.
    big[0] = 0xff;
    assert_eq!(size(&big), Err(RepackError::Malformed));
    assert_eq!(size(b"00000000x12\0"), Err(RepackError::Malformed));
}

#[test]
fn a_ustar_prefix_is_part_of_the_name_only_in_a_ustar_header() {
    let with_prefix = patched(header(b"a.png", 0, b'0'), 345, b"Example");
    assert_eq!(entries_of(&with_prefix, 0).unwrap()[0].0, b"Example/a.png");
    let old = patched(with_prefix, 257, b"\0\0\0\0\0\0");
    assert_eq!(entries_of(&old, 0).unwrap()[0].0, b"a.png");
}

#[test]
fn a_pax_size_overrides_the_header_size() {
    let pax = pax_record("size", b"5");
    let mut bytes = header(b"PaxHeader", pax.len() as u64, b'x').to_vec();
    bytes.extend_from_slice(&pax);
    bytes.resize(bytes.len().div_ceil(512) * 512, 0);
    bytes.extend_from_slice(&header(b"a.png", 0, b'0'));
    bytes.extend_from_slice(b"12345");
    bytes.resize(bytes.len().div_ceil(512) * 512, 0);
    bytes.extend_from_slice(&[0; 1024]);
    assert_eq!(
        entries(&bytes, &Limits::default()),
        Ok(vec![(b"a.png".to_vec(), 5, true)])
    );
}

#[test]
fn the_sandbox_is_used_where_bubblewrap_works() {
    let Some(tool) = bsdtar() else { return };
    assert!(!tool.is_sandboxed());
    // Bubblewrap itself, without Nimbus: if this runs, so must the check.
    let works = Command::new("/usr/bin/bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !works {
        eprintln!("skipped: bubblewrap does not run here");
        return;
    }
    let sandboxed = Tool::sandboxed(&tool.program, Path::new("/usr/bin/bwrap")).unwrap();
    assert!(sandboxed.is_sandboxed());
}

#[test]
fn tool_errors_say_what_is_wrong() {
    assert_eq!(ToolError::Missing.to_string(), "bsdtar is not installed");
    assert_eq!(
        ToolError::SandboxFailed.to_string(),
        "bubblewrap could not run bsdtar"
    );
}

#[test]
fn a_system_program_passes_the_checks_and_other_things_do_not() {
    // Root's own, in root's folders: as `bsdtar` is.
    let sh = Tool::unsandboxed(Path::new("/usr/bin/sh")).unwrap();
    assert!(!sh.is_sandboxed());
    assert_eq!(
        Tool::unsandboxed(Path::new("/usr/bin")),
        Err(ToolError::NotExecutable)
    );
    // A path through a file: not missing, but not something to run.
    assert_eq!(
        Tool::unsandboxed(Path::new("/usr/bin/sh/bsdtar")),
        Err(ToolError::Unsafe)
    );
}

#[test]
fn above_its_folder_only_a_sticky_folder_may_be_writable_by_others() {
    let dir = stub_dir();
    let program = stub(dir.path(), "exit 0");
    if Tool::unsandboxed(&program).is_err() {
        eprintln!("skipped: the temporary folder is not safe for a stub");
        return;
    }
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(Tool::unsandboxed(&program), Err(ToolError::Unsafe));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o1777)).unwrap();
    assert!(Tool::unsandboxed(&program).is_ok());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn the_reason_for_no_sandbox_names_bubblewrap() {
    use super::tool::sandbox_reason;
    assert_eq!(sandbox_reason(None), "bubblewrap is not installed");
    assert_eq!(
        sandbox_reason(Some(ToolError::Missing)),
        "bubblewrap is not installed"
    );
    assert_eq!(
        sandbox_reason(Some(ToolError::NotExecutable)),
        "bubblewrap is not an executable file"
    );
    assert_eq!(
        sandbox_reason(Some(ToolError::Unsafe)),
        "bubblewrap, or a folder it is in, can be changed by other users"
    );
    assert_eq!(
        sandbox_reason(Some(ToolError::SandboxFailed)),
        "bubblewrap could not run bsdtar"
    );
}

#[test]
fn a_throttled_check_asks_first_then_once_per_interval() {
    let asked = std::cell::Cell::new(0);
    let check = throttled(Duration::from_millis(40), || {
        asked.set(asked.get() + 1);
        false
    });
    // The first entry is asked about at once: a small archive stops too.
    assert!(!check());
    assert_eq!(asked.get(), 1);
    assert!(!check());
    assert!(!check());
    assert_eq!(asked.get(), 1, "not again within the interval");
    std::thread::sleep(Duration::from_millis(50));
    assert!(!check());
    assert_eq!(asked.get(), 2, "again once the interval passed");
}

#[test]
fn a_throttled_check_asks_every_time_with_no_interval() {
    let asked = std::cell::Cell::new(0);
    let check = throttled(Duration::ZERO, || {
        asked.set(asked.get() + 1);
        false
    });
    for _ in 0..5 {
        assert!(!check());
    }
    assert_eq!(asked.get(), 5);
}

#[test]
fn a_throttled_check_that_said_yes_keeps_saying_yes() {
    let asked = std::cell::Cell::new(0);
    let check = throttled(Duration::from_secs(60), || {
        asked.set(asked.get() + 1);
        true
    });
    assert!(check());
    assert!(check());
    assert_eq!(asked.get(), 1);
}

#[test]
fn a_removal_stops_a_repack_at_the_next_entry() {
    // A cancel that says yes from its third call on (the run's start,
    // the first entry, then the second): a three-page archive stops
    // there, not after a 32nd entry it never has.
    let Some(tool) = bsdtar() else { return };
    let dir = tempfile::tempdir().unwrap();
    let path = write_fixture(
        dir.path(),
        "a.cbr",
        &rar5(&[
            ("1.png", &page(1)),
            ("2.png", &page(2)),
            ("3.png", &page(3)),
        ]),
    );
    let repacker = Repacker::new(tool, Limits::default());
    let calls = std::cell::Cell::new(0);
    let cancel = throttled(Duration::ZERO, || {
        calls.set(calls.get() + 1);
        calls.get() > 2
    });
    assert_eq!(
        repacker.repack(&path, Vec::new(), &cancel).map(|_| ()),
        Err(RepackError::Cancelled)
    );
    assert_eq!(calls.get(), 3, "stopped at the second entry");
}

#[test]
fn no_sandbox_is_said_as_the_system_repacker_runs() {
    // Whatever this machine has: the answer agrees with the tool found.
    let system = Repacker::system();
    assert_eq!(
        Repacker::unsandboxed(),
        system.as_ref().is_some_and(|r| !r.tool().is_sandboxed())
    );
    if let Some(r) = system {
        eprintln!(
            "this machine repacks sandboxed: {}",
            r.tool().is_sandboxed()
        );
    }
}
