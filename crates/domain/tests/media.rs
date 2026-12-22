// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Container sniffing. Every input is a synthetic header built here; no
//! real media is kept in the repository.

use domain::media::{Container, SNIFF_LEN, sniff};
use proptest::prelude::*;

/// An EBML size in `len` bytes (1 to 8), not necessarily the shortest.
fn size(value: u64, len: u32) -> Vec<u8> {
    let marker = 1u64 << (7 * len);
    assert!(value < marker - 1, "{value} does not fit in {len} bytes");
    let raw = marker | value;
    raw.to_be_bytes()[8 - len as usize..].to_vec()
}

/// An element: id bytes as written, a size of `len` bytes, the body.
fn element(id: &[u8], len: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend(size(body.len() as u64, len));
    out.extend_from_slice(body);
    out
}

const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
const DOC_TYPE: [u8; 2] = [0x42, 0x82];
const VERSION: [u8; 2] = [0x42, 0x86];
const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const VOID: [u8; 1] = [0xEC];
const UNKNOWN_SIZE: [u8; 1] = [0xFF];

/// An EBML header with the given children, then a Segment of unknown size
/// and some cluster-like filler.
fn ebml(children: &[Vec<u8>]) -> Vec<u8> {
    let mut out = element(&EBML, 2, &children.concat());
    out.extend(SEGMENT);
    out.extend(UNKNOWN_SIZE);
    out.extend([0x1F, 0x43, 0xB6, 0x75, 0x80]);
    out
}

fn doc(name: &[u8]) -> Vec<u8> {
    element(&DOC_TYPE, 1, name)
}

fn version() -> Vec<u8> {
    element(&VERSION, 1, &[1])
}

fn ftyp(major: [u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
    let size = 16 + 4 * compatible.len();
    let mut out = u32::try_from(size).unwrap().to_be_bytes().to_vec();
    out.extend(b"ftyp");
    out.extend(major);
    out.extend([0, 0, 2, 0]);
    for brand in compatible {
        out.extend(*brand);
    }
    // The next box, so the file goes on.
    out.extend([0, 0, 0, 8]);
    out.extend(b"free");
    out
}

#[test]
fn recognised_containers() {
    let mut padded = doc(b"matroska\0\0");
    padded.splice(0..0, version());
    let mut long_header = element(&EBML, 8, &[version(), doc(b"webm")].concat());
    long_header.extend(element(&SEGMENT, 8, &[0; 4]));
    let mut voids = element(&EBML, 2, &doc(b"matroska"));
    voids.extend(element(&VOID, 1, &[0; 3]));
    voids.extend(element(&VOID, 4, &[]));
    voids.extend(SEGMENT);
    voids.extend(size(1000, 3));

    let cases: [(&str, Vec<u8>, Container); 13] = [
        (
            "matroska",
            ebml(&[version(), doc(b"matroska")]),
            Container::Matroska,
        ),
        ("webm", ebml(&[doc(b"webm"), version()]), Container::WebM),
        ("zero padded doc type", ebml(&[padded]), Container::Matroska),
        ("long sizes, sized segment", long_header, Container::WebM),
        ("void before segment", voids, Container::Matroska),
        (
            "crc child",
            ebml(&[element(&[0xBF], 1, &[0; 4]), doc(b"webm")]),
            Container::WebM,
        ),
        (
            "isom",
            ftyp(*b"isom", &[b"isom", b"iso2", b"avc1", b"mp41"]),
            Container::Mp4,
        ),
        ("mp42 alone", ftyp(*b"mp42", &[]), Container::Mp4),
        ("dash", ftyp(*b"dash", &[b"iso6", b"mp41"]), Container::Mp4),
        ("m4v", ftyp(*b"M4V ", &[b"M4V ", b"mp42"]), Container::Mp4),
        ("iso5", ftyp(*b"iso5", &[b"iso5"]), Container::Mp4),
        (
            "unknown major, video compatible",
            ftyp(*b"zzzz", &[b"abcd", b"iso4"]),
            Container::Mp4,
        ),
        (
            "3gp video",
            ftyp(*b"3gp4", &[b"isom", b"3gp4"]),
            Container::Mp4,
        ),
    ];
    for (name, bytes, want) in cases {
        assert_eq!(sniff(&bytes), Some(want), "{name}");
        // Anything after the header changes nothing.
        let mut longer = bytes.clone();
        longer.extend([0xAA; 64]);
        assert_eq!(sniff(&longer), Some(want), "{name}, longer");
    }
}

#[test]
fn refused_inputs() {
    let mut header_past_prefix =
        element(&EBML, 2, &[doc(b"matroska"), vec![0xEC, 0x81, 0]].concat());
    header_past_prefix.truncate(6);
    let two_doc_types = ebml(&[doc(b"matroska"), doc(b"matroska")]);
    let mut no_segment = element(&EBML, 1, &doc(b"matroska"));
    no_segment.extend(element(&[0x1F, 0x43, 0xB6, 0x75], 1, &[]));
    let mut child_past_header = element(&EBML, 1, &doc(b"matroska"));
    // The doc type claims one byte more than the header holds.
    child_past_header[7] += 1;
    child_past_header.extend(SEGMENT);
    child_past_header.extend(UNKNOWN_SIZE);
    let mut unknown_header = EBML.to_vec();
    unknown_header.extend(UNKNOWN_SIZE);
    unknown_header.extend(doc(b"matroska"));
    unknown_header.extend(SEGMENT);
    unknown_header.extend(UNKNOWN_SIZE);
    let mut segment_cut = element(&EBML, 1, &doc(b"webm"));
    segment_cut.extend(SEGMENT);
    let mut size_too_long = EBML.to_vec();
    size_too_long.extend([0x00, 0x81]);
    let mut big_ftyp = ftyp(*b"isom", &[b"isom"; 300]);
    big_ftyp.truncate(16 + 4 * 300);
    let mut ftyp_cut = ftyp(*b"isom", &[b"isom", b"mp42"]);
    ftyp_cut.truncate(20);
    let mut ftyp_odd = ftyp(*b"isom", &[b"isom"]);
    ftyp_odd[3] = 21;
    let mut ftyp_large_size = ftyp(*b"isom", &[b"isom"]);
    ftyp_large_size[..4].copy_from_slice(&[0, 0, 0, 1]);
    let mut ftyp_to_end = ftyp(*b"isom", &[b"isom"]);
    ftyp_to_end[..4].copy_from_slice(&[0, 0, 0, 0]);

    let cases: [(&str, Vec<u8>); 28] = [
        ("empty", Vec::new()),
        ("one byte", vec![0x1A]),
        ("magic only", EBML.to_vec()),
        (
            "playlist",
            b"#EXTM3U\n#EXTINF:-1,Example\nhttp://feed.example.test/a.mkv\n".to_vec(),
        ),
        ("edit list", b"# mpv EDL v0\nexample.mkv,0,10\n".to_vec()),
        ("edl url", b"edl://example.mkv,0,10".to_vec()),
        (
            "html",
            b"<!DOCTYPE html><html><body>Example</body></html>".to_vec(),
        ),
        ("text", b"Example Episode 01".to_vec()),
        ("other doc type", ebml(&[doc(b"matroskb")])),
        ("doc type case", ebml(&[doc(b"WebM")])),
        ("doc type prefix", ebml(&[doc(b"webmx")])),
        ("empty doc type", ebml(&[doc(b"")])),
        ("no doc type", ebml(&[version()])),
        ("two doc types", two_doc_types),
        ("header past the bytes", header_past_prefix),
        ("child past the header", child_past_header),
        ("unknown header size", unknown_header),
        ("no segment", no_segment),
        ("segment size cut", segment_cut),
        ("size of nine bytes", size_too_long),
        (
            "audio only m4a",
            ftyp(*b"M4A ", &[b"M4A ", b"mp42", b"isom"]),
        ),
        ("audiobook", ftyp(*b"M4B ", &[b"M4B ", b"isom"])),
        ("image", ftyp(*b"heic", &[b"mif1", b"heic", b"isom"])),
        ("quicktime", ftyp(*b"qt  ", &[b"qt  "])),
        ("no video brand", ftyp(*b"abcd", &[b"efgh"])),
        ("ftyp too big", big_ftyp),
        ("ftyp cut", ftyp_cut),
        ("ftyp not whole brands", ftyp_odd),
    ];
    for (name, bytes) in cases {
        assert_eq!(sniff(&bytes), None, "{name}");
    }
    assert_eq!(sniff(&ftyp_large_size), None, "64-bit ftyp size");
    assert_eq!(sniff(&ftyp_to_end), None, "ftyp to the end of the file");
    // `ftyp` must be at offset 4, not anywhere.
    let mut shifted = vec![0];
    shifted.extend(ftyp(*b"isom", &[b"isom"]));
    assert_eq!(sniff(&shifted), None, "ftyp at offset 5");
}

#[test]
fn only_the_prefix_is_read() {
    // A header that needs more than the prefix is refused even when the
    // bytes are there: the Segment starts past `SNIFF_LEN`.
    let filler = element(&[0x42, 0xF7], 2, &vec![0; SNIFF_LEN]);
    let bytes = ebml(&[filler, doc(b"matroska")]);
    assert!(bytes.len() > SNIFF_LEN);
    assert_eq!(sniff(&bytes), None);
    // Just inside it is fine.
    let filler = element(&[0x42, 0xF7], 2, &vec![0; SNIFF_LEN - 64]);
    assert_eq!(
        sniff(&ebml(&[filler, doc(b"matroska")])),
        Some(Container::Matroska)
    );
}

#[test]
fn names_and_extensions() {
    let all = [Container::Matroska, Container::WebM, Container::Mp4];
    let names: Vec<_> = all.iter().map(|c| c.as_str()).collect();
    let extensions: Vec<_> = all.iter().map(|c| c.extension()).collect();
    assert_eq!(names, ["matroska", "webm", "mp4"]);
    assert_eq!(extensions, ["mkv", "webm", "mp4"]);
}

proptest! {
    #[test]
    fn random_bytes_never_match(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        // The odds of random bytes passing are about 2^-32 per check.
        prop_assert_eq!(sniff(&bytes), None);
    }

    #[test]
    fn a_match_has_its_magic(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
        // With the magic forced in, sniffing must still never panic, and a
        // match keeps the magic.
        for magic_at_4 in [false, true] {
            let mut b = bytes.clone();
            if magic_at_4 {
                b.splice(0..0, [0, 0, 0, 24, b'f', b't', b'y', b'p']);
            } else {
                b.splice(0..0, EBML);
            }
            if let Some(c) = sniff(&b) {
                if c == Container::Mp4 {
                    prop_assert_eq!(&b[4..8], b"ftyp");
                } else {
                    prop_assert_eq!(&b[..4], &EBML[..]);
                }
            }
        }
    }

    #[test]
    fn every_cut_of_a_header_is_safe(cut in 0usize..64, webm in any::<bool>(), len in 1u32..=8) {
        let name: &[u8] = if webm { b"webm" } else { b"matroska" };
        let mut bytes = element(&EBML, len, &[version(), doc(name)].concat());
        bytes.extend(SEGMENT);
        bytes.extend(size(0, len));
        let whole = sniff(&bytes);
        prop_assert!(whole.is_some());
        let cut = cut.min(bytes.len());
        if cut < bytes.len() {
            prop_assert_eq!(sniff(&bytes[..cut]), None);
        }
    }

    #[test]
    fn mutations_never_panic(
        flips in proptest::collection::vec((0usize..40, any::<u8>()), 0..8),
        mp4 in any::<bool>(),
    ) {
        let mut bytes = if mp4 {
            ftyp(*b"isom", &[b"isom", b"mp42"])
        } else {
            ebml(&[version(), doc(b"matroska")])
        };
        for (at, value) in flips {
            if let Some(b) = bytes.get_mut(at) {
                *b = value;
            }
        }
        let _ = sniff(&bytes);
    }
}
