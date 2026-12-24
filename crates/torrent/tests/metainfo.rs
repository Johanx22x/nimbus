// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Metainfo validation. Every torrent here is built by the test, with
//! made-up names; none describes real content.

use std::collections::BTreeMap;

use domain::download::InfoHash;
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use torrent::DecodeError;
use torrent::metainfo::{Limits, Metainfo, MetainfoError};
use torrent::names::NameError;

/// A bencode value to build test torrents with.
#[derive(Clone)]
enum B {
    I(i64),
    S(Vec<u8>),
    L(Vec<B>),
    D(BTreeMap<Vec<u8>, B>),
}

fn s(v: &str) -> B {
    B::S(v.as_bytes().to_vec())
}

fn d(items: Vec<(&str, B)>) -> B {
    B::D(
        items
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn set(b: &mut B, key: &[u8], value: B) {
    if let B::D(m) = b {
        m.insert(key.to_vec(), value);
    }
}

fn enc(b: &B) -> Vec<u8> {
    let mut out = Vec::new();
    enc_into(b, &mut out);
    out
}

fn enc_into(b: &B, out: &mut Vec<u8>) {
    match b {
        B::I(i) => out.extend(format!("i{i}e").bytes()),
        B::S(v) => {
            out.extend(format!("{}:", v.len()).bytes());
            out.extend(v);
        }
        B::L(l) => {
            out.push(b'l');
            for x in l {
                enc_into(x, out);
            }
            out.push(b'e');
        }
        B::D(m) => {
            out.push(b'd');
            for (k, v) in m {
                enc_into(&B::S(k.clone()), out);
                enc_into(v, out);
            }
            out.push(b'e');
        }
    }
}

const K: i64 = 16 * 1024;
const KU: u64 = 16 * 1024;

fn torrent(info: B) -> Vec<u8> {
    enc(&d(vec![("info", info)]))
}

fn hashes(n: usize) -> B {
    B::S(vec![0xab; 20 * n])
}

fn file(len: i64, path: &[&str]) -> B {
    d(vec![
        ("length", B::I(len)),
        ("path", B::L(path.iter().map(|p| s(p)).collect())),
    ])
}

fn raw_file(len: i64, path: Vec<Vec<u8>>) -> B {
    d(vec![
        ("length", B::I(len)),
        ("path", B::L(path.into_iter().map(B::S).collect())),
    ])
}

fn multi(files: Vec<B>, piece_len: i64, pieces: usize) -> B {
    d(vec![
        ("files", B::L(files)),
        ("name", s("Sample Title")),
        ("piece length", B::I(piece_len)),
        ("pieces", hashes(pieces)),
    ])
}

fn single(name: &[u8], len: i64, piece_len: i64, pieces: usize) -> B {
    d(vec![
        ("length", B::I(len)),
        ("name", B::S(name.to_vec())),
        ("piece length", B::I(piece_len)),
        ("pieces", hashes(pieces)),
    ])
}

fn check(bytes: &[u8]) -> Result<Metainfo, MetainfoError> {
    Metainfo::from_torrent(bytes)
}

use MetainfoError as E;

/// Spike S3's hostile table (docs/spikes/s3.md), now answered by our
/// checks instead of the engine's.
#[test]
#[allow(clippy::too_many_lines)] // One table, one row per spike case.
fn spike_s3_hostile_table() {
    let many: Vec<B> = (0..200_000)
        .map(|i| file(1, &[&format!("f{i}.bin")]))
        .collect();
    let symlink = d(vec![
        ("attr", s("l")),
        ("length", B::I(1000)),
        ("path", B::L(vec![s("x.cbz")])),
        ("symlink path", B::L(vec![s(""), s("etc"), s("passwd")])),
    ]);
    let cases: Vec<(&str, Vec<u8>, Result<(), E>)> = vec![
        (
            "baseline: valid single file",
            torrent(single(b"ok.cbz", 1000, K, 1)),
            Ok(()),
        ),
        (
            "path component '..'",
            torrent(multi(vec![file(1000, &["..", "evil.cbz"])], K, 1)),
            Err(E::Name(NameError::Dots)),
        ),
        (
            "separator inside a component",
            torrent(multi(vec![file(1000, &["a/../../evil.cbz"])], K, 1)),
            Err(E::Name(NameError::Separator)),
        ),
        (
            "backslash inside a component",
            torrent(multi(vec![file(1000, &["..\\evil.cbz"])], K, 1)),
            Err(E::Name(NameError::Separator)),
        ),
        (
            "single-file name '../evil.cbz'",
            torrent(single(b"../evil.cbz", 1000, K, 1)),
            Err(E::Name(NameError::Separator)),
        ),
        (
            "single-file name '/tmp/evil.cbz'",
            torrent(single(b"/tmp/evil.cbz", 1000, K, 1)),
            Err(E::Name(NameError::Separator)),
        ),
        (
            "single-file name '..'",
            torrent(single(b"..", 1000, K, 1)),
            Err(E::Name(NameError::Dots)),
        ),
        (
            "empty first component ['', 'etc', 'x.cbz']",
            torrent(multi(vec![file(1000, &["", "etc", "x.cbz"])], K, 1)),
            Err(E::Name(NameError::Empty)),
        ),
        (
            "component '.'",
            torrent(multi(vec![file(1000, &[".", "x.cbz"])], K, 1)),
            Err(E::Name(NameError::Dots)),
        ),
        (
            "NUL byte in name",
            torrent(single(b"a\0b.cbz", 1000, K, 1)),
            Err(E::Name(NameError::Control)),
        ),
        (
            "newline and ANSI escape in name",
            torrent(single(b"a\n\x1b[31mb.cbz", 1000, K, 1)),
            Err(E::Name(NameError::Control)),
        ),
        (
            "duplicate file names",
            torrent(multi(
                vec![file(500, &["x.cbz"]), file(500, &["x.cbz"])],
                K,
                1,
            )),
            Err(E::DuplicatePath),
        ),
        (
            "piece length 0",
            torrent(single(b"x.cbz", 1000, 0, 1)),
            Err(E::PieceLength(0)),
        ),
        (
            "piece length negative",
            torrent(single(b"x.cbz", 1000, -1, 1)),
            Err(E::PieceLength(-1)),
        ),
        (
            "too few piece hashes (1 for 64)",
            torrent(single(b"x.cbz", 64 * K, K, 1)),
            Err(E::PieceCount {
                expected: 64,
                found: 1,
            }),
        ),
        (
            "total length 2^62",
            torrent(single(b"x.cbz", 1 << 62, K, 1)),
            Err(E::TotalSize),
        ),
        (
            "total length 1 TiB, 16 KiB pieces",
            torrent(single(b"x.cbz", 1 << 40, K, 1)),
            Err(E::TotalSize),
        ),
        (
            "zero length",
            torrent(single(b"x.cbz", 0, K, 1)),
            Err(E::TotalSize),
        ),
        (
            "200,000 files",
            torrent(multi(many, K, 1)),
            // Refused by the decoder's value cap before files are counted.
            Err(E::Bencode(DecodeError::TooManyValues)),
        ),
        (
            "symlink attr to /etc/passwd",
            torrent(multi(vec![symlink], K, 1)),
            Err(E::Symlink),
        ),
    ];
    for (name, bytes, expected) in cases {
        let got = check(&bytes).map(|_| ());
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn a_valid_multi_file_torrent() {
    let info = multi(
        vec![
            file(20 * K, &["Sample Title v01.cbz"]),
            file(12 * K, &["extras", "Sample Title v01 Extra.cbz"]),
        ],
        K,
        32,
    );
    let bytes = enc(&d(vec![
        ("announce", s("udp://tracker.example:6969/announce")),
        (
            "announce-list",
            B::L(vec![
                B::L(vec![s("udp://tracker.example:6969/announce")]),
                B::L(vec![s("file:///etc/passwd"), s("https://tracker.test/a")]),
            ]),
        ),
        ("url-list", B::L(vec![s("https://seed.example/")])),
        ("comment", s("anything")),
        ("info", info.clone()),
    ]));
    let meta = check(&bytes).expect("valid");
    let info_bytes = enc(&info);
    assert_eq!(meta.info_bytes(), info_bytes.as_slice());
    let v1: [u8; 20] = Sha1::digest(&info_bytes).into();
    assert_eq!(meta.info_hashes.v1(), Some(InfoHash::V1(v1)));
    assert_eq!(meta.info_hashes.v2(), None);
    assert_eq!(meta.info_hashes.primary().to_string().len(), 40);
    assert_eq!(meta.name, "Sample Title");
    assert!(meta.multi_file);
    assert_eq!(meta.total_size, 32 * KU);
    assert_eq!(meta.piece_length, KU);
    assert_eq!(meta.files.len(), 2);
    assert_eq!(meta.files[1].path, ["extras", "Sample Title v01 Extra.cbz"]);
    assert_eq!(meta.files[1].index, 1);
    assert_eq!(
        meta.trackers,
        [
            "udp://tracker.example:6969/announce",
            "https://tracker.test/a"
        ]
    );

    // What the engine gets: our trackers and the same info dictionary,
    // nothing else from the file.
    let rebuilt = meta.to_torrent();
    let again = check(&rebuilt).expect("rebuilt is valid");
    assert_eq!(again, meta);
    let text = String::from_utf8_lossy(&rebuilt);
    assert!(!text.contains("url-list") && !text.contains("comment"));
    assert!(!text.contains("file:///"));
}

#[test]
fn a_torrent_without_trackers_rebuilds() {
    let meta = check(&torrent(single(b"x.cbz", 1000, K, 1))).expect("valid");
    assert_eq!(meta.trackers, Vec::<String>::new());
    assert_eq!(check(&meta.to_torrent()), Ok(meta));
}

#[test]
fn pad_files_are_kept_but_not_selectable() {
    let pad = d(vec![
        ("attr", s("p")),
        ("length", B::I(4 * K)),
        ("path", B::L(vec![s(".pad"), s("4096")])),
    ]);
    let bytes = torrent(multi(
        vec![file(12 * K, &["a.cbz"]), pad, file(16 * K, &["b.cbz"])],
        K,
        32,
    ));
    let meta = check(&bytes).expect("valid");
    assert_eq!(meta.files.len(), 3);
    let selectable: Vec<usize> = meta.selectable().map(|f| f.index).collect();
    assert_eq!(selectable, [0, 2]);
}

#[test]
fn private_flag() {
    let mut info = single(b"x.cbz", 1000, K, 1);
    set(&mut info, b"private", B::I(1));
    assert!(check(&torrent(info.clone())).expect("valid").private);
    set(&mut info, b"private", B::I(7));
    assert_eq!(check(&torrent(info)), Err(E::Invalid("private")));
}

#[test]
fn piece_lengths() {
    for ok in [16 * 1024, 32 * 1024, 4 * 1024 * 1024, 64 * 1024 * 1024] {
        assert!(
            check(&torrent(single(b"x.cbz", 1000, ok, 1))).is_ok(),
            "{ok}"
        );
    }
    for bad in [
        1,
        8 * 1024,
        16 * 1024 + 1,
        48 * 1024,
        128 * 1024 * 1024,
        i64::MAX,
        i64::MIN,
    ] {
        assert_eq!(
            check(&torrent(single(b"x.cbz", 1000, bad, 1))),
            Err(E::PieceLength(bad)),
            "{bad}"
        );
    }
    // Hashes that are not a whole number of 20-byte digests.
    let mut info = single(b"x.cbz", 1000, K, 1);
    set(&mut info, b"pieces", B::S(vec![0; 19]));
    assert_eq!(check(&torrent(info)), Err(E::Invalid("pieces")));
    // Too many hashes is as wrong as too few.
    assert_eq!(
        check(&torrent(single(b"x.cbz", 1000, K, 2))),
        Err(E::PieceCount {
            expected: 1,
            found: 2
        })
    );
}

#[test]
fn hostile_names_in_files() {
    use NameError::*;
    let reject = |path: Vec<Vec<u8>>, expected: E| {
        let bytes = torrent(multi(vec![raw_file(1000, path.clone())], K, 1));
        assert_eq!(check(&bytes).map(|_| ()), Err(expected), "{path:?}");
    };
    reject(
        vec![b"/etc".to_vec(), b"passwd".to_vec()],
        E::Name(Separator),
    );
    reject(vec![b"C:".to_vec(), b"x.cbz".to_vec()], E::Name(Reserved));
    reject(vec![b"\xff\xfe.cbz".to_vec()], E::Name(NotUtf8));
    reject(vec![b"CON".to_vec()], E::Name(DeviceName));
    reject(vec![b"aux.cbz".to_vec()], E::Name(DeviceName));
    reject(
        vec![b"lpt1".to_vec(), b"x.cbz".to_vec()],
        E::Name(DeviceName),
    );
    reject(vec![b"x.cbz.".to_vec()], E::Name(TrailingDotOrSpace));
    reject(
        vec!["a\u{202e}zbc.cbz".as_bytes().to_vec()],
        E::Name(Control),
    );
    reject(vec![vec![b'a'; 256]], E::Name(TooLong));
    reject(vec![], E::Name(Empty));
    // The torrent's own name follows the same rules.
    let mut info = multi(vec![file(1000, &["x.cbz"])], K, 1);
    set(&mut info, b"name", s(".."));
    assert_eq!(check(&torrent(info)), Err(E::Name(Dots)));
    // A path component that is not a string.
    let bytes = torrent(multi(
        vec![d(vec![("length", B::I(10)), ("path", B::L(vec![B::I(1)]))])],
        K,
        1,
    ));
    assert_eq!(check(&bytes), Err(E::Invalid("path")));
}

#[test]
fn path_shape_caps() {
    let deep: Vec<String> = (0..16).map(|i| format!("d{i}")).collect();
    let refs: Vec<&str> = deep.iter().map(String::as_str).collect();
    // 16 components plus the torrent's folder.
    assert_eq!(
        check(&torrent(multi(vec![file(1000, &refs)], K, 1))),
        Err(E::PathTooLong)
    );
    assert!(check(&torrent(multi(vec![file(1000, &refs[..15])], K, 1))).is_ok());

    let limits = Limits {
        max_path_bytes: 1000,
        ..Limits::DEFAULT
    };
    let long = "a".repeat(250);
    let parts: Vec<&str> = std::iter::repeat_n(long.as_str(), 4).collect();
    // 13 bytes of folder, 4 x 250 bytes, 3 separators.
    let bytes = torrent(multi(vec![file(1000, &parts)], K, 1));
    assert_eq!(
        Metainfo::from_torrent_with(&bytes, &limits),
        Err(E::PathTooLong)
    );
    let bytes = torrent(multi(vec![file(1000, &parts[..3])], K, 1));
    assert!(Metainfo::from_torrent_with(&bytes, &limits).is_ok());
}

#[test]
fn file_count_cap() {
    let files = |n: usize| -> Vec<B> { (0..n).map(|i| file(1, &[&format!("f{i}")])).collect() };
    let max = Limits::DEFAULT.max_files;
    assert!(check(&torrent(multi(files(max), K, 1))).is_ok());
    assert_eq!(
        check(&torrent(multi(files(max + 1), K, 1))),
        Err(E::TooManyFiles)
    );
}

#[test]
fn colliding_paths() {
    let case = |files: Vec<B>| check(&torrent(multi(files, K, 1))).map(|_| ());
    assert_eq!(
        case(vec![file(500, &["A.cbz"]), file(500, &["a.CBZ"])]),
        Err(E::DuplicatePath)
    );
    // A file whose path is another file's folder.
    assert_eq!(
        case(vec![file(500, &["x"]), file(500, &["x", "y.cbz"])]),
        Err(E::DuplicatePath)
    );
    assert_eq!(
        case(vec![file(500, &["x", "y.cbz"]), file(500, &["X"])]),
        Err(E::DuplicatePath)
    );
    assert_eq!(
        case(vec![file(500, &["x", "a.cbz"]), file(500, &["x", "b.cbz"])]),
        Ok(())
    );
    // Names a file system that ignores case or normalisation merges.
    for (a, b) in [
        ("\u{c4}.cbz", "\u{e4}.cbz"),
        ("caf\u{e9}.cbz", "cafe\u{301}.cbz"),
        ("\u{fb01}le.cbz", "file.cbz"),
        ("\u{212a}.cbz", "k.cbz"),
    ] {
        assert_eq!(
            case(vec![file(500, &[a]), file(500, &[b])]),
            Err(E::DuplicatePath),
            "{a} {b}"
        );
        assert_eq!(
            case(vec![file(500, &[a, "x.cbz"]), file(500, &[b])]),
            Err(E::DuplicatePath),
            "{a} {b}"
        );
    }
}

#[test]
fn look_alike_and_hidden_names() {
    let name = |n: &str| check(&torrent(multi(vec![file(500, &[n])], K, 1))).map(|_| ());
    for (bad, error) in [
        ("a\u{2215}b.cbz", NameError::LookAlike),
        ("a\u{ff0f}b.cbz", NameError::LookAlike),
        ("\u{2025}", NameError::LookAlike),
        ("\u{ff0e}\u{ff0e}", NameError::LookAlike),
        (" a.cbz", NameError::LeadingSpace),
        ("\u{3164}", NameError::Control),
        ("a\u{e0041}.cbz", NameError::Control),
        ("a\u{fe0f}.cbz", NameError::Control),
    ] {
        assert_eq!(name(bad), Err(E::Name(error)), "{bad:?}");
    }
}

#[test]
fn local_trackers_are_dropped() {
    let bytes = enc(&d(vec![
        ("announce", s("http://192.168.1.1/announce")),
        (
            "announce-list",
            B::L(vec![B::L(vec![
                s("udp://127.0.0.1:6969"),
                s("http://localhost/a"),
                s("http://[fd00::1]/a"),
                s("http://127.1/a"),
                s("https://tracker.test/a"),
            ])]),
        ),
        ("info", single(b"x.cbz", 1000, K, 1)),
    ]));
    let meta = check(&bytes).expect("valid");
    assert_eq!(meta.trackers, ["https://tracker.test/a"]);
}

#[test]
fn malformed_documents() {
    assert_eq!(check(b""), Err(E::Bencode(DecodeError::UnexpectedEnd)));
    assert_eq!(check(b"i1e"), Err(E::Missing("root")));
    assert_eq!(check(b"de"), Err(E::Missing("info")));
    assert_eq!(check(b"d4:infoi1ee"), Err(E::Missing("info")));
    let mut trailing = torrent(single(b"x.cbz", 1000, K, 1));
    trailing.push(b'x');
    assert!(matches!(
        check(&trailing),
        Err(E::Bencode(DecodeError::TrailingData(_)))
    ));
    // Both `length` and `files`, or neither.
    let mut both = single(b"x.cbz", 1000, K, 1);
    set(&mut both, b"files", B::L(vec![file(1000, &["x"])]));
    assert_eq!(check(&torrent(both)), Err(E::Invalid("files")));
    assert_eq!(
        check(&torrent(multi(vec![], K, 0))),
        Err(E::Invalid("files"))
    );
    let negative = torrent(multi(vec![file(-5, &["x"])], K, 1));
    assert_eq!(check(&negative), Err(E::Invalid("length")));
    // A deep document is refused by the decoder, without recursion.
    let mut deep = b"d4:info".to_vec();
    deep.extend(vec![b'l'; 100_000]);
    assert_eq!(check(&deep), Err(E::Bencode(DecodeError::TooDeep)));
    // The info dictionary alone, as a magnet link fetches it.
    let info = enc(&single(b"x.cbz", 1000, K, 1));
    let from_info = Metainfo::from_info(&info).expect("valid info");
    assert_eq!(
        from_info.info_hashes,
        check(&torrent(single(b"x.cbz", 1000, K, 1)))
            .expect("valid")
            .info_hashes
    );
    assert_eq!(Metainfo::from_info(b"le"), Err(E::Missing("info")));
}

#[test]
fn size_cap_comes_before_parsing() {
    let limits = Limits {
        max_bytes: 64,
        ..Limits::DEFAULT
    };
    let big = vec![b'x'; 65];
    assert_eq!(Metainfo::from_torrent_with(&big, &limits), Err(E::TooLarge));
    assert_eq!(Metainfo::from_info_with(&big, &limits), Err(E::TooLarge));
    let over = vec![b'x'; Limits::DEFAULT.max_bytes + 1];
    assert_eq!(check(&over), Err(E::TooLarge));
}

#[test]
fn custom_limits() {
    let limits = Limits {
        max_files: 2,
        max_total_size: 2000,
        ..Limits::DEFAULT
    };
    let three = torrent(multi(
        vec![file(1, &["a"]), file(1, &["b"]), file(1, &["c"])],
        K,
        1,
    ));
    assert_eq!(
        Metainfo::from_torrent_with(&three, &limits),
        Err(E::TooManyFiles)
    );
    let big = torrent(single(b"x.cbz", 3000, K, 1));
    assert_eq!(
        Metainfo::from_torrent_with(&big, &limits),
        Err(E::TotalSize)
    );
}

fn leaf(length: i64, root: Option<Vec<u8>>) -> B {
    let mut fields = vec![("length", B::I(length))];
    if let Some(root) = root {
        fields.push(("pieces root", B::S(root)));
    }
    d(vec![("", d(fields))])
}

fn v2_info(name: &str, file_tree: B, piece_len: i64) -> B {
    d(vec![
        ("file tree", file_tree),
        ("meta version", B::I(2)),
        ("name", s(name)),
        ("piece length", B::I(piece_len)),
    ])
}

#[test]
fn v2_torrents() {
    let info = v2_info(
        "Sample Title",
        d(vec![
            ("a.cbz", leaf(3 * K, Some(vec![1; 32]))),
            ("sub", d(vec![("b.cbz", leaf(10, Some(vec![2; 32])))])),
        ]),
        K,
    );
    let mut layers = d(vec![]);
    set(&mut layers, &[1; 32], B::S(vec![0; 32 * 3]));
    let bytes = enc(&d(vec![("info", info.clone()), ("piece layers", layers)]));
    let meta = check(&bytes).expect("valid v2");
    let v2: [u8; 32] = Sha256::digest(enc(&info)).into();
    assert_eq!(meta.info_hashes.v2(), Some(InfoHash::V2(v2)));
    assert_eq!(meta.info_hashes.v1(), None);
    assert_eq!(meta.info_hashes.primary().to_string().len(), 64);
    assert_eq!(meta.files.len(), 2);
    assert_eq!(meta.files[1].path, ["sub", "b.cbz"]);
    assert_eq!(meta.total_size, 3 * KU + 10);

    // A piece layer of the wrong length, or missing.
    let mut short = d(vec![]);
    set(&mut short, &[1; 32], B::S(vec![0; 32]));
    let bytes = enc(&d(vec![("info", info.clone()), ("piece layers", short)]));
    assert_eq!(check(&bytes), Err(E::Invalid("piece layers")));
    let bytes = enc(&d(vec![
        ("info", info.clone()),
        ("piece layers", d(vec![])),
    ]));
    assert_eq!(check(&bytes), Err(E::Missing("piece layers")));
    // No `piece layers` at all, with a file larger than a piece.
    assert_eq!(
        check(&torrent(info.clone())),
        Err(E::Missing("piece layers"))
    );
    // Fetched metadata is the info dictionary alone: its layers come
    // from peers.
    assert!(Metainfo::from_info(&enc(&info)).is_ok());
    // The copy Nimbus saves keeps no layers: it reads back with
    // `from_saved`, which still checks layers that are there.
    let saved = meta.to_torrent();
    assert_eq!(check(&saved), Err(E::Missing("piece layers")));
    assert_eq!(Metainfo::from_saved(&saved), Ok(meta.clone()));
    let mut short = d(vec![]);
    set(&mut short, &[1; 32], B::S(vec![0; 32]));
    let bytes = enc(&d(vec![("info", info.clone()), ("piece layers", short)]));
    assert_eq!(
        Metainfo::from_saved(&bytes),
        Err(E::Invalid("piece layers"))
    );
    // Files no larger than a piece need no layer.
    let small = v2_info(
        "Sample Title",
        d(vec![
            ("a.cbz", leaf(K, Some(vec![1; 32]))),
            ("b.cbz", leaf(10, Some(vec![2; 32]))),
        ]),
        K,
    );
    assert!(check(&torrent(small)).is_ok());

    // Single file: the tree holds one file named as the torrent.
    let one = v2_info("x.cbz", d(vec![("x.cbz", leaf(10, Some(vec![3; 32])))]), K);
    let meta = check(&torrent(one)).expect("valid single v2");
    assert!(!meta.multi_file);

    let mut v3 = v2_info("x", d(vec![("x", leaf(10, Some(vec![1; 32])))]), K);
    set(&mut v3, b"meta version", B::I(3));
    assert_eq!(check(&torrent(v3)), Err(E::UnsupportedVersion(3)));
}

#[test]
fn hostile_v2_trees() {
    let hostile = |file_tree: B| check(&torrent(v2_info("Sample Title", file_tree, K)));
    assert_eq!(
        hostile(d(vec![("..", d(vec![("x", leaf(10, Some(vec![1; 32])))]))])),
        Err(E::Name(NameError::Dots))
    );
    assert_eq!(
        hostile(d(vec![("a/b", leaf(10, Some(vec![1; 32])))])),
        Err(E::Name(NameError::Separator))
    );
    assert_eq!(
        hostile(d(vec![("x", leaf(10, None))])),
        Err(E::Missing("pieces root"))
    );
    assert_eq!(
        hostile(d(vec![("x", leaf(10, Some(vec![1; 31])))])),
        Err(E::Invalid("pieces root"))
    );
    assert_eq!(hostile(d(vec![])), Err(E::Invalid("file tree")));
    assert_eq!(
        hostile(d(vec![("empty", d(vec![]))])),
        Err(E::Invalid("file tree"))
    );
    // A file node with something besides its leaf.
    let mut mixed = leaf(10, Some(vec![1; 32]));
    set(&mut mixed, b"y", leaf(10, Some(vec![1; 32])));
    assert_eq!(hostile(d(vec![("x", mixed)])), Err(E::Invalid("file tree")));

    // The same, named as the torrent, so it looks like a single file:
    // the `..` beside the leaf must not slip past the name checks.
    let mut escape = leaf(10, Some(vec![1; 32]));
    set(
        &mut escape,
        b"..",
        d(vec![("evil.cbz", leaf(10, Some(vec![2; 32])))]),
    );
    let single_v2 = v2_info("x.cbz", d(vec![("x.cbz", escape.clone())]), K);
    assert!(check(&torrent(single_v2)).is_err());
    // And in a hybrid whose v1 half is a single file.
    let mut hybrid = v2_info("x.cbz", d(vec![("x.cbz", escape)]), K);
    set(&mut hybrid, b"length", B::I(10));
    set(&mut hybrid, b"pieces", hashes(1));
    assert!(check(&torrent(hybrid)).is_err());
    // A hybrid whose v1 half is a single file and v2 half a folder.
    let mut split = v2_info(
        "x.cbz",
        d(vec![(
            "x.cbz",
            d(vec![("x.cbz", leaf(10, Some(vec![1; 32])))]),
        )]),
        K,
    );
    set(&mut split, b"length", B::I(10));
    set(&mut split, b"pieces", hashes(1));
    assert_eq!(check(&torrent(split)), Err(E::HybridMismatch));
    let mut deep = leaf(10, Some(vec![1; 32]));
    for i in 0..40 {
        deep = d(vec![(if i % 2 == 0 { "a" } else { "b" }, deep)]);
    }
    assert_eq!(hostile(deep), Err(E::PathTooLong));
    assert_eq!(
        hostile(d(vec![(
            "x",
            d(vec![("", d(vec![("attr", s("l")), ("length", B::I(10))]))])
        )])),
        Err(E::Symlink)
    );
}

#[test]
fn hybrid_torrents_must_agree() {
    let file_tree = d(vec![
        ("a.cbz", leaf(10, Some(vec![1; 32]))),
        ("b.cbz", leaf(20, Some(vec![2; 32]))),
    ]);
    let hybrid = |files: Vec<B>, pieces: usize| {
        let mut info = v2_info("Sample Title", file_tree.clone(), K);
        set(&mut info, b"files", B::L(files));
        set(&mut info, b"pieces", hashes(pieces));
        torrent(info)
    };
    let pad = d(vec![
        ("attr", s("p")),
        ("length", B::I(K - 10)),
        ("path", B::L(vec![s(".pad"), s("x")])),
    ]);
    let meta = check(&hybrid(
        vec![file(10, &["a.cbz"]), pad, file(20, &["b.cbz"])],
        2,
    ))
    .expect("valid hybrid");
    assert!(meta.info_hashes.v1().is_some() && meta.info_hashes.v2().is_some());
    assert_eq!(meta.selectable().count(), 2);

    // The v1 list names another file than the v2 tree.
    assert_eq!(
        check(&hybrid(vec![file(10, &["a.cbz"]), file(20, &["c.cbz"])], 1)),
        Err(E::HybridMismatch)
    );
}

#[test]
fn info_hashes_match() {
    let meta = check(&torrent(single(b"x.cbz", 1000, K, 1))).expect("valid");
    let other = check(&torrent(single(b"y.cbz", 1000, K, 1))).expect("valid");
    assert!(meta.info_hashes.matches(&meta.info_hashes));
    assert!(!meta.info_hashes.matches(&other.info_hashes));
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    fn valid() -> Vec<u8> {
        torrent(multi(
            vec![
                file(20 * K, &["a", "Sample Title v01.cbz"]),
                file(12 * K, &["b.cbz"]),
            ],
            K,
            32,
        ))
    }

    proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..4096)) {
            let _ = Metainfo::from_torrent(&bytes);
            let _ = Metainfo::from_info(&bytes);
        }

        /// Bytes shaped like bencode, where the decoder branches most.
        #[test]
        fn bencode_soup_never_panics(text in "[dleiI0-9:\\-a-z]{0,512}") {
            let _ = Metainfo::from_torrent(text.as_bytes());
        }

        /// A valid torrent with bytes changed, then cut.
        #[test]
        fn mutated_torrents_never_panic(
            edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
            cut in any::<prop::sample::Index>(),
        ) {
            let mut bytes = valid();
            for (at, byte) in edits {
                let i = at.index(bytes.len());
                bytes[i] = byte;
            }
            let _ = Metainfo::from_torrent(&bytes);
            let end = cut.index(bytes.len());
            let _ = Metainfo::from_torrent(&bytes[..end]);
        }

        /// Whatever passes has only names the rules allow.
        #[test]
        fn accepted_names_follow_the_rules(
            names in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..12), 1..4),
        ) {
            let files: Vec<B> = names
                .iter()
                .enumerate()
                .map(|(i, n)| raw_file(10, vec![format!("d{i}").into_bytes(), n.clone()]))
                .collect();
            if let Ok(meta) = Metainfo::from_torrent(&torrent(multi(files, K, 1))) {
                for file in &meta.files {
                    for part in &file.path {
                        prop_assert_eq!(
                            torrent::names::check_component(part.as_bytes()),
                            Ok(part.as_str())
                        );
                    }
                }
            }
        }

        #[test]
        fn valid_torrents_round_trip(
            sizes in prop::collection::vec(1i64..100_000, 1..20),
            power in 14u32..27,
        ) {
            let piece = 1i64 << power;
            let total: i64 = sizes.iter().sum();
            let pieces = usize::try_from((total + piece - 1) / piece).unwrap_or(0);
            let files = sizes
                .iter()
                .enumerate()
                .map(|(i, &len)| file(len, &[&format!("v{i:02}.cbz")]))
                .collect();
            let meta = Metainfo::from_torrent(&torrent(multi(files, piece, pieces)))
                .expect("valid");
            prop_assert_eq!(meta.files.len(), sizes.len());
            prop_assert_eq!(meta.total_size, u64::try_from(total).unwrap_or(0));
            prop_assert_eq!(Metainfo::from_torrent(&meta.to_torrent()), Ok(meta));
        }
    }
}
