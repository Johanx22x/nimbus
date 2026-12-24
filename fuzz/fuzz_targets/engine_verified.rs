// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The verified-pieces record (`crates/torrent/src/verified.rs`) from
//! arbitrary bytes, read as a start reads it, against a fictional
//! two-file torrent whose files are on disk. The first byte picks how
//! the rest is used: as a whole record; as a record body with its digest
//! made right, as someone who can write the engine root would; or as
//! bytes spliced into the real record, with the digest made right.
//! Whatever is trusted is a bitfield of the torrent's length, with no
//! bit past the last piece and at least one set; nothing panics.

#![no_main]

use std::path::PathBuf;
use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use sha2::{Digest as _, Sha256};
use torrent::metainfo::Metainfo;

const PIECE: usize = 16 * 1024;
const SUBS: usize = 5000;
const VIDEO: usize = 3 * PIECE;
const PIECES: usize = (SUBS + VIDEO).div_ceil(PIECE);

struct Fixture {
    metainfo: Metainfo,
    folder: PathBuf,
    record: String,
}

static FIXTURE: LazyLock<Fixture> = LazyLock::new(|| {
    let mut bytes = format!(
        "d4:infod5:filesld6:lengthi{SUBS}e4:pathl14:Example 01.assee\
         d6:lengthi{VIDEO}e4:pathl14:Example 01.mkveee\
         4:name7:Example12:piece lengthi{PIECE}e6:pieces{}:",
        PIECES * 20
    )
    .into_bytes();
    bytes.extend(vec![7u8; PIECES * 20]);
    bytes.extend_from_slice(b"ee");
    let metainfo = Metainfo::from_torrent(&bytes).expect("valid");
    let folder = std::env::temp_dir().join(format!("nimbus-fuzz-verified-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("Example 01.ass"), vec![1u8; SUBS]).expect("write");
    std::fs::write(folder.join("Example 01.mkv"), vec![2u8; VIDEO]).expect("write");
    let record = torrent::fuzzing::write_verified(&metainfo, &[0xF0], &folder).expect("record");
    Fixture {
        metainfo,
        folder,
        record,
    }
});

fn with_digest(body: &[u8]) -> Vec<u8> {
    let mut out = body.to_vec();
    let digest = Sha256::digest(body);
    out.extend_from_slice(b"sha256 ");
    for b in digest {
        out.extend_from_slice(format!("{b:02x}").as_bytes());
    }
    out.push(b'\n');
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let f = &*FIXTURE;
    let text = match mode % 3 {
        0 => rest.to_vec(),
        1 => with_digest(rest),
        _ => {
            // Bytes spliced into the real body at a place the next two
            // bytes pick, replacing as many as the third says.
            let body = &f.record.as_bytes()[..f.record.rfind("sha256 ").expect("digest")];
            let [a, b, cut, noise @ ..] = rest else {
                return;
            };
            let at = usize::from(u16::from_le_bytes([*a, *b])) % (body.len() + 1);
            let end = (at + usize::from(*cut)).min(body.len());
            let mut spliced = body.to_vec();
            spliced.splice(at..end, noise.iter().copied());
            with_digest(&spliced)
        }
    };
    let Some(bits) = torrent::fuzzing::read_verified(&text, &f.metainfo, &f.folder) else {
        return;
    };
    assert_eq!(bits.len(), PIECES.div_ceil(8), "bitfield length");
    let spare = PIECES.div_ceil(8) * 8 - PIECES;
    let last = *bits.last().expect("one byte");
    assert_eq!(last & ((1u8 << spare) - 1), 0, "a bit past the last piece");
    assert!(bits.iter().any(|&b| b != 0), "no piece claimed");
});
