// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page loader: cache budget and background prefetch.

mod common;

use std::io::Cursor;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use common::{jpeg, png, stored, zip};
use reader::{
    ArchiveSource, BookLimits, DecodeError, LoaderConfig, PageLoader, PageSource, ReaderError,
    TargetSize,
};

fn book(pages: usize, side: u32) -> Arc<dyn PageSource> {
    let names: Vec<String> = (1..=pages).map(|i| format!("p{i}.png")).collect();
    let items: Vec<_> = names.iter().map(|n| stored(n, png(side, side))).collect();
    Arc::new(
        ArchiveSource::from_reader(Box::new(Cursor::new(zip(&items))), BookLimits::default())
            .unwrap(),
    )
}

#[test]
fn prefetch_decodes_the_neighbours() {
    let (tx, rx) = mpsc::channel();
    let config = LoaderConfig {
        prefetch: 2,
        ..LoaderConfig::default()
    };
    let loader = PageLoader::with_callback(
        book(10, 8),
        config,
        Some(Box::new(move |i| {
            let _ = tx.send(i);
        })),
    )
    .unwrap();
    loader.focus(5);
    let mut ready: Vec<usize> = (0..5)
        .map(|_| {
            rx.recv_timeout(Duration::from_secs(10))
                .expect("prefetch stalled")
        })
        .collect();
    ready.sort_unstable();
    assert_eq!(ready, [3, 4, 5, 6, 7]);
    for i in 3..=7 {
        assert!(loader.cached(i).is_some(), "page {i} not cached");
    }
    assert!(loader.cached(2).is_none());
    assert_eq!(loader.cache_bytes(), 5 * 8 * 8 * 4);
}

/// Waits until the prefetch thread has been quiet for half a second.
fn settle(rx: &mpsc::Receiver<usize>) -> usize {
    let mut count = 0;
    while rx.recv_timeout(Duration::from_millis(500)).is_ok() {
        count += 1;
    }
    count
}

#[test]
fn prefetch_never_evicts_the_focused_page() {
    // Room for two pages, five wanted: the neighbours must not push out
    // the page on screen.
    let page_bytes = 8 * 8 * 4;
    let (tx, rx) = mpsc::channel();
    let config = LoaderConfig {
        prefetch: 2,
        cache_bytes: 2 * page_bytes,
        ..LoaderConfig::default()
    };
    let loader = PageLoader::with_callback(
        book(10, 8),
        config,
        Some(Box::new(move |i| {
            let _ = tx.send(i);
        })),
    )
    .unwrap();
    loader.focus(5);
    settle(&rx);
    assert!(loader.cached(5).is_some(), "the focused page was evicted");
    assert!(loader.cache_bytes() <= 2 * page_bytes);
}

#[test]
fn drop_does_not_wait_for_queued_prefetch() {
    let page = jpeg(1000, 1000);
    let names: Vec<String> = (1..=31).map(|i| format!("p{i}.jpg")).collect();
    let items: Vec<_> = names.iter().map(|n| stored(n, page.clone())).collect();
    let source: Arc<dyn PageSource> = Arc::new(
        ArchiveSource::from_reader(Box::new(Cursor::new(zip(&items))), BookLimits::default())
            .unwrap(),
    );
    let (tx, rx) = mpsc::channel();
    let config = LoaderConfig {
        prefetch: 15,
        ..LoaderConfig::default()
    };
    let loader = PageLoader::with_callback(
        source,
        config,
        Some(Box::new(move |i| {
            let _ = tx.send(i);
        })),
    )
    .unwrap();
    loader.focus(15);
    drop(loader);
    // Only the page being decoded when the loader went away may finish.
    let decoded = rx.try_iter().count();
    assert!(decoded <= 2, "{decoded} pages decoded after drop");
}

#[test]
fn the_cache_stays_within_its_budget() {
    let page_bytes = 16 * 16 * 4;
    let config = LoaderConfig {
        prefetch: 0,
        cache_bytes: 3 * page_bytes,
        ..LoaderConfig::default()
    };
    let loader = PageLoader::new(book(10, 16), config).unwrap();
    for i in 0..10 {
        let page = loader.get(i).unwrap();
        assert_eq!(page.byte_size(), page_bytes);
        assert!(loader.cache_bytes() <= 3 * page_bytes);
    }
    assert_eq!(loader.cached_pages(), 3);
    assert!(loader.cached(9).is_some() && loader.cached(6).is_none());
}

#[test]
fn decode_errors_name_the_page() {
    let items = [
        stored("p1.png", png(1, 1)),
        stored("p2.png", b"not an image".to_vec()),
    ];
    let source: Arc<dyn PageSource> = Arc::new(
        ArchiveSource::from_reader(Box::new(Cursor::new(zip(&items))), BookLimits::default())
            .unwrap(),
    );
    let loader = PageLoader::new(source, LoaderConfig::default()).unwrap();
    loader.focus(0);
    assert!(loader.get(0).is_ok());
    assert!(matches!(
        loader.get(1),
        Err(ReaderError::Decode {
            index: 1,
            source: DecodeError::UnsupportedFormat
        })
    ));
    assert!(matches!(
        loader.get(2),
        Err(ReaderError::PageOutOfRange { .. })
    ));
}

/// Memory the cache holds for a book of 2000×3000 pages. Run with
/// `cargo test --release -p reader --test loader -- --ignored --nocapture`.
#[test]
#[ignore = "measurement, not a check"]
#[allow(clippy::cast_precision_loss)]
fn measure_cache_memory() {
    let page = jpeg(2000, 3000);
    let names: Vec<String> = (1..=12).map(|i| format!("p{i}.jpg")).collect();
    let items: Vec<_> = names.iter().map(|n| stored(n, page.clone())).collect();
    let bytes = zip(&items);
    for target in [
        None,
        Some(TargetSize {
            max_width: 1000,
            max_height: 1500,
        }),
    ] {
        let source: Arc<dyn PageSource> = Arc::new(
            ArchiveSource::from_reader(Box::new(Cursor::new(bytes.clone())), BookLimits::default())
                .unwrap(),
        );
        let (tx, rx) = mpsc::channel();
        let config = LoaderConfig {
            target,
            ..LoaderConfig::default()
        };
        let loader = PageLoader::with_callback(
            source,
            config,
            Some(Box::new(move |i| {
                let _ = tx.send(i);
            })),
        )
        .unwrap();
        for focus in [0, 1, 2, 3, 4, 5, 6] {
            loader.focus(focus);
            while rx.recv_timeout(Duration::from_millis(500)).is_ok() {}
        }
        println!(
            "target {target:?}: {} pages cached, {:.1} MiB of pixels (budget {:.1} MiB)",
            loader.cached_pages(),
            loader.cache_bytes() as f64 / f64::from(1 << 20),
            config.cache_bytes as f64 / f64::from(1 << 20),
        );
        // Process memory as the kernel sees it, decoder buffers included.
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        for line in status
            .lines()
            .filter(|l| l.starts_with("VmRSS") || l.starts_with("VmHWM"))
        {
            println!("  {line}");
        }
    }
}
