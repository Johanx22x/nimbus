// SPDX-FileCopyrightText: 2026 The Teno contributors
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
