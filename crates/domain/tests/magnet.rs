// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Magnet link checks. Hashes and hosts are made up.

use domain::download::InfoHash;
use domain::magnet::{MAX_DISPLAY_NAME, MAX_MAGNET_BYTES, MAX_TRACKERS, Magnet, MagnetError};

const HEX: &str = "000102030405060708090a0b0c0d0e0f10111213";
const BASE32: &str = "AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQT";
const V2: &str = "1220000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

fn v1() -> InfoHash {
    let mut hash = [0u8; 20];
    for (i, b) in hash.iter_mut().enumerate() {
        *b = u8::try_from(i).unwrap_or(0);
    }
    InfoHash::V1(hash)
}

#[test]
fn a_typical_link() {
    let link = format!(
        "magnet:?xt=urn:btih:{HEX}&dn=Sample+Title+v01-05%20%28Digital%29\
         &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce&tr=https://tracker.test/a"
    );
    let magnet = Magnet::parse(&link).expect("valid");
    assert_eq!(magnet.info_hashes().v1(), Some(v1()));
    assert_eq!(magnet.info_hashes().v2(), None);
    assert_eq!(magnet.display_name(), Some("Sample Title v01-05 (Digital)"));
    assert_eq!(
        magnet.trackers(),
        [
            "udp://tracker.example:6969/announce",
            "https://tracker.test/a"
        ]
    );
    assert_eq!(magnet.dropped(), 0);
}

#[test]
fn hash_forms() {
    let hex = Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}")).expect("hex");
    let upper =
        Magnet::parse(&format!("MAGNET:?xt=URN:BTIH:{}", HEX.to_uppercase())).expect("upper case");
    let base32 = Magnet::parse(&format!("magnet:?xt=urn:btih:{BASE32}")).expect("base32");
    assert_eq!(hex.info_hashes(), upper.info_hashes());
    assert_eq!(hex.info_hashes(), base32.info_hashes());

    let v2 = Magnet::parse(&format!("magnet:?xt=urn:btmh:{V2}")).expect("v2");
    assert!(v2.info_hashes().v1().is_none());
    assert_eq!(v2.info_hashes().primary().to_string(), V2[4..]);

    let hybrid =
        Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btmh:{V2}")).expect("hybrid");
    assert!(hybrid.info_hashes().v1().is_some() && hybrid.info_hashes().v2().is_some());
    assert!(hybrid.info_hashes().matches(&hex.info_hashes()));
    assert!(hybrid.info_hashes().matches(&v2.info_hashes()));
    // The same hash twice is one hash.
    assert!(Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{BASE32}")).is_ok());
}

#[test]
fn refused_links() {
    let cases: Vec<(String, MagnetError)> = vec![
        ("https://tracker.example/".into(), MagnetError::NotMagnet),
        ("magnet:".into(), MagnetError::NotMagnet),
        (String::new(), MagnetError::NotMagnet),
        ("magnet:?dn=x".into(), MagnetError::MissingHash),
        ("magnet:?xt=urn:sha1:abc".into(), MagnetError::MissingHash),
        ("magnet:?xt=urn:btih:abc".into(), MagnetError::BadHash),
        (
            format!("magnet:?xt=urn:btih:{}", &HEX[..39]),
            MagnetError::BadHash,
        ),
        (
            format!("magnet:?xt=urn:btih:{}g", &HEX[..39]),
            MagnetError::BadHash,
        ),
        (
            "magnet:?xt=urn:btih:11111111111111111111111111111111".into(),
            MagnetError::BadHash,
        ),
        (
            format!("magnet:?xt=urn:btmh:1114{}", &V2[4..]),
            MagnetError::BadHash,
        ),
        (
            format!("magnet:?xt=urn:btmh:{}", &V2[..60]),
            MagnetError::BadHash,
        ),
        (
            format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{}", "ff".repeat(20)),
            MagnetError::ConflictingHashes,
        ),
        (
            format!(
                "magnet:?xt=urn:btmh:{V2}&xt=urn:btmh:1220{}",
                "ff".repeat(32)
            ),
            MagnetError::ConflictingHashes,
        ),
        (
            format!("magnet:?xt=urn:btih:{HEX}&dn=%"),
            MagnetError::BadEncoding,
        ),
        (
            format!("magnet:?xt=urn:btih:{HEX}&dn=%ff%fe"),
            MagnetError::BadEncoding,
        ),
        (
            format!("magnet:?xt=urn:btih:{HEX}&d%n=x"),
            MagnetError::BadEncoding,
        ),
    ];
    for (link, expected) in cases {
        assert_eq!(Magnet::parse(&link), Err(expected), "{link}");
    }
    let long = format!(
        "magnet:?xt=urn:btih:{HEX}&dn={}",
        "a".repeat(MAX_MAGNET_BYTES)
    );
    assert_eq!(Magnet::parse(&long), Err(MagnetError::TooLong));
    // A multi-byte char across the scheme's end is not a panic.
    assert_eq!(Magnet::parse("magnet:é?xt"), Err(MagnetError::NotMagnet));
    assert_eq!(Magnet::parse("magnét:?xt"), Err(MagnetError::NotMagnet));
}

#[test]
fn unwanted_parameters_are_dropped() {
    let link = format!(
        "magnet:?xt=urn:btih:{HEX}&ws=https://seed.example/&xs=https://files.example/x.torrent\
         &as=https://files.example/y&x.pe=192.0.2.1:6881&so=0,2&kt=a+b&xl=10\
         &tr=file:///etc/passwd&tr=javascript:x&tr=wss://tracker.example/\
         &tr=udp://tracker.example:1&tr=udp://tracker.example:1&xt=urn:other:1"
    );
    let magnet = Magnet::parse(&link).expect("valid");
    assert_eq!(magnet.trackers(), ["udp://tracker.example:1"]);
    // ws, xs, as, x.pe, so, kt, xl; three bad trackers and a repeat; xt.
    assert_eq!(magnet.dropped(), 12);
}

#[test]
fn tracker_cap() {
    let trackers = (0..100).fold(String::new(), |mut out, i| {
        use std::fmt::Write as _;
        let _ = write!(out, "&tr=udp://t{i}.tracker.example:1");
        out
    });
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}{trackers}")).expect("valid");
    assert_eq!(magnet.trackers().len(), MAX_TRACKERS);
    assert_eq!(magnet.dropped(), 100 - MAX_TRACKERS);
    assert_eq!(magnet.trackers()[0], "udp://t0.tracker.example:1");
}

#[test]
fn display_names_are_cleaned() {
    let parse = |dn: &str| {
        Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&dn={dn}"))
            .expect("valid")
            .display_name()
            .map(str::to_owned)
    };
    assert_eq!(
        parse("Sample%00Title%0A%1B[31m%E2%80%AEv01").as_deref(),
        Some("Sample Title [31mv01")
    );
    assert_eq!(parse("%20%20"), None);
    // Kept for display only, so a path-like name is shown as text.
    assert_eq!(
        parse("../../etc/passwd").as_deref(),
        Some("../../etc/passwd")
    );
    let long = parse(&"a".repeat(1000)).expect("kept");
    assert_eq!(long.chars().count(), MAX_DISPLAY_NAME);
}

mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn any_string_never_panics(text in "\\PC{0,512}") {
            let _ = Magnet::parse(&text);
            let _ = Magnet::parse(&format!("magnet:?{text}"));
        }

        #[test]
        fn magnet_soup_never_panics(text in "[a-zA-Z0-9:?&=%+./\\-]{0,300}") {
            if let Ok(magnet) = Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&{text}")) {
                prop_assert!(magnet.trackers().len() <= MAX_TRACKERS);
                for tracker in magnet.trackers() {
                    prop_assert!(domain::magnet::check_tracker(tracker));
                }
                if let Some(name) = magnet.display_name() {
                    prop_assert!(!name.chars().any(char::is_control));
                }
            }
        }

        #[test]
        fn any_hex_hash_round_trips(bytes in prop::array::uniform20(any::<u8>())) {
            let hex: String = bytes.iter().fold(String::new(), |mut s, b| {
                use std::fmt::Write as _;
                let _ = write!(s, "{b:02x}");
                s
            });
            let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).expect("valid");
            prop_assert_eq!(magnet.info_hashes().v1(), Some(InfoHash::V1(bytes)));
            prop_assert_eq!(magnet.info_hashes().primary().to_string(), hex);
        }
    }
}
