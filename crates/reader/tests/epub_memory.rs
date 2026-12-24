// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Peak memory of a spine that repeats one image with a long name. This
//! file holds a single test so the process peak is its own.

// The peak is read from Linux's `/proc/self/status`.
#![cfg(target_os = "linux")]

mod common;

use std::io::Cursor;

use common::{deflated, png, stored, zip};
use reader::{BookLimits, EpubSource, PageSource};

/// Peak resident memory of this process, in KiB, from the kernel.
fn peak_rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        .expect("VmHWM in /proc/self/status")
}

#[test]
fn ten_thousand_references_to_a_long_name_stay_small() {
    // A 60 KB name: cloned into each of 10,000 pages it would take 600 MB.
    let name = format!("{}.png", "n".repeat(60_000));
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>T</dc:title>
<meta property="rendition:layout">pre-paginated</meta></metadata>
<manifest><item id="i" href="{name}" media-type="image/png"/></manifest>
<spine>{}</spine></package>"#,
        r#"<itemref idref="i"/>"#.repeat(10_000)
    );
    let bytes = zip(&[
        stored("mimetype", b"application/epub+zip".to_vec()),
        stored(
            "META-INF/container.xml",
            br#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
        ),
        deflated("content.opf", opf.into_bytes()),
        stored(&name, png(1, 1)),
    ]);
    let source =
        EpubSource::from_reader(Box::new(Cursor::new(bytes)), BookLimits::default()).unwrap();
    assert_eq!(source.len(), 10_000);
    let peak = peak_rss_kib();
    println!("peak RSS {peak} KiB");
    assert!(peak < 50 * 1024, "peak RSS {peak} KiB");
}
