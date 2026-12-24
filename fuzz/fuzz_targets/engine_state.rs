// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine's saved state from arbitrary bytes, read as the next start
//! reads it: a state file (format 1 or 2) against a saved .torrent. The
//! first byte picks one of a few fictional torrents, or, past them, the
//! rest is the .torrent and the state file split at the first NUL.
//! Whatever reads back selects only real files, and saving it again
//! reads back the same.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;

const K: usize = 16 * 1024;

/// Bencode, enough for the fixtures: keys must be given sorted.
enum B {
    I(usize),
    S(Vec<u8>),
    L(Vec<B>),
    D(Vec<(&'static str, B)>),
}

fn s(text: &str) -> B {
    B::S(text.as_bytes().to_vec())
}

fn enc(b: &B, out: &mut Vec<u8>) {
    match b {
        B::I(i) => out.extend(format!("i{i}e").bytes()),
        B::S(v) => {
            out.extend(format!("{}:", v.len()).bytes());
            out.extend(v);
        }
        B::L(l) => {
            out.push(b'l');
            l.iter().for_each(|x| enc(x, out));
            out.push(b'e');
        }
        B::D(m) => {
            out.push(b'd');
            for (k, v) in m {
                enc(&s(k), out);
                enc(v, out);
            }
            out.push(b'e');
        }
    }
}

fn file(length: usize, path: &[&str], pad: bool) -> B {
    let mut fields = Vec::new();
    if pad {
        fields.push(("attr", s("p")));
    }
    fields.push(("length", B::I(length)));
    fields.push(("path", B::L(path.iter().map(|p| s(p)).collect())));
    B::D(fields)
}

fn leaf(length: usize, root: u8) -> B {
    B::D(vec![(
        "",
        B::D(vec![
            ("length", B::I(length)),
            ("pieces root", B::S(vec![root; 32])),
        ]),
    )])
}

fn torrent(info: B, layers: Option<(u8, usize)>) -> Vec<u8> {
    let mut root = vec![
        ("announce", s("udp://tracker.example:6969/announce")),
        ("info", info),
    ];
    if let Some((root_byte, pieces)) = layers {
        // A dictionary keyed by the pieces root, which is not text: built
        // by hand below.
        let mut out = Vec::new();
        out.push(b'd');
        enc(&B::S(vec![root_byte; 32]), &mut out);
        enc(&B::S(vec![0; 32 * pieces]), &mut out);
        out.push(b'e');
        root.push(("piece layers", B::S(out)));
    }
    let mut out = Vec::new();
    out.push(b'd');
    for (k, v) in &root {
        enc(&s(k), &mut out);
        match (k, v) {
            (&"piece layers", B::S(raw)) => out.extend(raw),
            _ => enc(v, &mut out),
        }
    }
    out.push(b'e');
    out
}

static FIXTURES: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
    let single = B::D(vec![
        ("length", B::I(10)),
        ("name", s("Example Manga v01.cbz")),
        ("piece length", B::I(K)),
        ("pieces", B::S(vec![7; 20])),
    ]);
    let multi = B::D(vec![
        (
            "files",
            B::L(vec![
                file(12 * K, &["Example Manga v01.cbz"], false),
                file(4 * K, &[".pad", "4096"], true),
                file(16 * K, &["extras", "Example Manga v01 Extra.cbz"], false),
            ]),
        ),
        ("name", s("Example Manga")),
        ("piece length", B::I(K)),
        ("pieces", B::S(vec![7; 40])),
    ]);
    let tree = || {
        B::D(vec![
            ("Example Manga v01.cbz", leaf(3 * K, 1)),
            ("Example Manga v02.cbz", leaf(20, 2)),
        ])
    };
    let v2 = B::D(vec![
        ("file tree", tree()),
        ("meta version", B::I(2)),
        ("name", s("Example Manga")),
        ("piece length", B::I(K)),
    ]);
    let hybrid = B::D(vec![
        ("file tree", tree()),
        (
            "files",
            B::L(vec![
                file(3 * K, &["Example Manga v01.cbz"], false),
                file(20, &["Example Manga v02.cbz"], false),
            ]),
        ),
        ("meta version", B::I(2)),
        ("name", s("Example Manga")),
        ("piece length", B::I(K)),
        ("pieces", B::S(vec![7; 80])),
    ]);
    vec![
        torrent(single, None),
        torrent(multi, None),
        torrent(v2, Some((1, 3))),
        torrent(hybrid, Some((1, 3))),
    ]
});

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let (torrent, state) = match FIXTURES.get(usize::from(pick)) {
        Some(fixture) => (fixture.as_slice(), rest),
        None => match rest.iter().position(|&b| b == 0) {
            Some(at) => (&rest[..at], &rest[at + 1..]),
            None => (rest, &[][..]),
        },
    };
    let Some(read) = torrent::fuzzing::read_state(torrent, state) else {
        return;
    };
    assert!(!read.selected.is_empty());
    assert!(read.selected.windows(2).all(|w| w[0] < w[1]));
    for &i in &read.selected {
        let file = read.metainfo.files.get(i).expect("a selected file exists");
        assert!(!file.pad, "padding selected");
    }
    assert!(
        read.round_trips,
        "saved again, the state reads back otherwise"
    );
});
