// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Feed parsing against hand-written fictional fixtures (ADR 0004).

use std::path::PathBuf;

use sources::Limits;
use sources::feed::{FeedError, FeedKind, parse, parse_caps};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn parse_fixture(name: &str) -> sources::feed::Feed {
    parse(&fixture(name), "feed-1", &Limits::default()).unwrap()
}

#[test]
fn rss_items() {
    let feed = parse_fixture("rss.xml");
    assert_eq!(feed.kind, FeedKind::Rss);
    assert_eq!(feed.title.as_deref(), Some("Example Feed"));
    assert_eq!(feed.link.as_deref(), Some("https://feed.example.org/"));
    assert_eq!(feed.description.as_deref(), Some("Releases & more"));
    assert!(!feed.truncated && !feed.incomplete);
    assert_eq!(feed.skipped, 1);
    assert_eq!(feed.items.len(), 4);

    let first = &feed.items[0];
    assert_eq!(first.title, "[Group A] Sample Title - 01 (1080p)");
    // The BitTorrent enclosure wins over the item link.
    assert_eq!(
        first.link.as_deref(),
        Some("https://files.example.org/1.torrent")
    );
    assert_eq!(first.guid.as_deref(), Some("sample-0001"));
    assert_eq!(
        first.published.map(|t| t.to_string()).as_deref(),
        Some("2026-03-01T12:30:00Z")
    );
    assert_eq!(first.categories, ["Video"]);
    // The extension size element ranks over the enclosure length.
    assert_eq!(first.size, Some(734_003_200));
    assert_eq!(first.seeders, Some(12));
    assert_eq!(first.leechers, Some(3));
    assert_eq!(
        first.infohash.map(|h| h.to_string()).as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert!(first.magnet.is_none());
    assert_eq!(first.source_feed, "feed-1");

    let second = &feed.items[1];
    assert_eq!(second.title, "Group B &mdash; <Sample> Title & Co");
    assert!(second.link.is_none());
    let magnet = second.magnet.as_ref().unwrap();
    assert_eq!(magnet.display_name(), Some("Sample Title"));
    assert_eq!(second.infohash, Some(magnet.info_hashes().primary()));
    assert_eq!(second.published, None);

    let third = &feed.items[2];
    assert_eq!(third.title, "Sample Title \u{2013} 03 <v2>");
    assert_eq!(
        third.link.as_deref(),
        Some("https://files.example.org/3.torrent")
    );
    assert_eq!(
        third.published.map(|t| t.to_string()).as_deref(),
        Some("2026-03-03T08:00:00Z")
    );

    // Links that are not http(s), a negative length and a malformed
    // magnet are all dropped; the item stays for its title.
    let fifth = &feed.items[3];
    assert_eq!(fifth.title, "Sample Title - 05");
    assert_eq!((fifth.link.as_ref(), fifth.magnet.as_ref()), (None, None));
    assert_eq!((fifth.size, fifth.infohash), (None, None));
}

#[test]
fn atom_entries() {
    let feed = parse_fixture("atom.xml");
    assert_eq!(feed.kind, FeedKind::Atom);
    assert_eq!(feed.title.as_deref(), Some("Example Feed"));
    assert_eq!(feed.description.as_deref(), Some("Fictional entries"));
    assert_eq!(feed.link.as_deref(), Some("https://feed.example.org/"));
    assert_eq!(feed.items.len(), 2);

    let first = &feed.items[0];
    assert_eq!(first.title, "Sample Title - 01 & extras");
    assert_eq!(
        first.link.as_deref(),
        Some("https://files.example.org/a1.torrent")
    );
    assert_eq!(
        first.guid.as_deref(),
        Some("urn:uuid:00000000-0000-4000-8000-000000000001")
    );
    // `published` wins over `updated`.
    assert_eq!(
        first.published.map(|t| t.to_string()).as_deref(),
        Some("2026-03-01T12:30:00Z")
    );
    assert_eq!(first.categories, ["Video", "Group A"]);
    assert!(first.magnet.is_some());

    let second = &feed.items[1];
    assert_eq!(second.title, "Sample Title - 02");
    assert_eq!(
        second.link.as_deref(),
        Some("https://feed.example.org/entry/2")
    );
    assert_eq!(
        second.published.map(|t| t.to_string()).as_deref(),
        Some("2026-03-02T10:00:00Z")
    );
}

#[test]
fn torznab_attributes() {
    let feed = parse_fixture("torznab.xml");
    assert_eq!(feed.kind, FeedKind::Torznab);
    assert_eq!(feed.title.as_deref(), Some("Example Indexer"));
    // Only an alternate link is the feed's link, not `rel="self"`.
    assert_eq!(feed.link, None);
    assert_eq!(feed.items.len(), 2);

    let first = &feed.items[0];
    assert_eq!(
        first.link.as_deref(),
        Some("https://indexer.example.org/download/42")
    );
    assert_eq!(first.size, Some(1_610_612_736));
    assert_eq!(first.seeders, Some(40));
    assert_eq!(first.leechers, Some(15));
    assert_eq!(first.categories, ["5000", "5070"]);
    assert_eq!(first.download_volume_factor, Some(0.0));
    assert_eq!(first.upload_volume_factor, Some(1.0));
    assert_eq!(first.attributes, [("grabs".to_owned(), "7".to_owned())]);
    assert_eq!(first.infohash.map(|h| h.to_string()), Some("1".repeat(40)));
    assert_eq!(
        first
            .magnet
            .as_ref()
            .map(|m| m.info_hashes().primary().to_string()),
        Some("1".repeat(40))
    );
    assert_eq!(
        first.published.map(|t| t.to_string()).as_deref(),
        Some("2026-03-02T17:00:00Z")
    );

    // A magnet that disagrees with the given info hash is dropped, and an
    // unreadable seeder count leaves peers as the leecher count.
    let second = &feed.items[1];
    assert_eq!(second.infohash.map(|h| h.to_string()), Some("2".repeat(40)));
    assert!(second.magnet.is_none());
    assert_eq!((second.seeders, second.leechers), (None, Some(9)));
}

#[test]
fn caps_document() {
    let caps = parse_caps(&fixture("caps.xml"), &Limits::default()).unwrap();
    assert_eq!(caps.server_title.as_deref(), Some("Example Indexer"));
    let limits = caps.limits.unwrap();
    assert_eq!((limits.max, limits.default), (Some(100), Some(50)));
    let modes: Vec<_> = caps
        .searches
        .iter()
        .map(|s| (s.mode.as_str(), s.available, s.params.join(",")))
        .collect();
    assert_eq!(
        modes,
        [
            ("search", true, "q".to_owned()),
            ("tv-search", true, "q,season,ep".to_owned()),
            ("movie-search", false, "q".to_owned()),
        ]
    );
    assert_eq!(caps.categories.len(), 2);
    assert_eq!(caps.categories[0].id, 5000);
    assert_eq!(caps.categories[0].name, "Category A");
    assert_eq!(caps.categories[0].subcategories.len(), 1);
    assert_eq!(caps.categories[0].subcategories[0].id, 5070);
    assert_eq!(caps.categories[1].name, "Category B");
    assert!(!caps.truncated);
}

#[test]
fn indexer_errors() {
    let want = FeedError::Indexer {
        code: "100".into(),
        description: "Incorrect user credentials".into(),
    };
    assert_eq!(
        parse(&fixture("error.xml"), "f", &Limits::default()),
        Err(want.clone())
    );
    assert_eq!(
        parse_caps(&fixture("error.xml"), &Limits::default()),
        Err(want)
    );
}

#[test]
fn caps_and_feeds_are_not_confused() {
    assert_eq!(
        parse(&fixture("caps.xml"), "f", &Limits::default()),
        Err(FeedError::NotAFeed)
    );
    assert_eq!(
        parse_caps(&fixture("rss.xml"), &Limits::default()),
        Err(FeedError::NotAFeed)
    );
}

#[test]
fn latin1_documents() {
    let mut doc =
        b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><rss><channel><item><title>Caf".to_vec();
    doc.push(0xE9);
    doc.extend_from_slice(b"</title></item></channel></rss>");
    let feed = parse(&doc, "f", &Limits::default()).unwrap();
    assert_eq!(feed.items[0].title, "Caf\u{e9}");
}

#[test]
fn empty_and_odd_documents() {
    let limits = Limits::default();
    assert_eq!(parse(b"", "f", &limits), Err(FeedError::NotAFeed));
    assert_eq!(parse(b"   ", "f", &limits), Err(FeedError::NotAFeed));
    assert_eq!(
        parse(b"<!-- only -->", "f", &limits),
        Err(FeedError::NotAFeed)
    );
    assert_eq!(parse(b"<<<", "f", &limits), Err(FeedError::Malformed));
    let empty = parse(b"<rss/>", "f", &limits).unwrap();
    assert_eq!(empty.items, []);
    let item = parse(b"<rss><channel><item/></channel></rss>", "f", &limits).unwrap();
    assert_eq!((item.items.len(), item.skipped), (0, 1));
}
