// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hostile and malformed documents: entity expansion, external entities,
//! deep nesting, oversized fields and documents, broken markup.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sources::Limits;
use sources::feed::{FeedError, parse, parse_caps};

fn hostile(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hostile")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn billion_laughs_is_not_expanded() {
    let feed = parse(&hostile("billion-laughs.xml"), "f", &Limits::default()).unwrap();
    // `&g;` is undeclared as far as the parser knows: dropped, not expanded.
    assert_eq!(feed.items[0].title, "Sample Title");
}

#[test]
fn external_entities_are_never_resolved() {
    let feed = parse(&hostile("external-entity.xml"), "f", &Limits::default()).unwrap();
    assert_eq!(feed.title.as_deref(), Some("Example Feed"));
    assert_eq!(feed.items[0].title, "Sample Title");
    let shown = format!("{feed:?}");
    assert!(!shown.contains("root:"), "file contents leaked: {shown}");
}

#[test]
fn truncated_documents_keep_what_came_before() {
    let feed = parse(&hostile("truncated.xml"), "f", &Limits::default()).unwrap();
    assert!(feed.incomplete);
    assert_eq!(feed.items[0].title, "Sample Title - 01");
    // The cut-off item is kept with what it had; its link never closed.
    assert_eq!(feed.items.len(), 2);
    assert_eq!(feed.items[1].link, None);
}

#[test]
fn mismatched_tags_do_not_fail_the_feed() {
    let feed = parse(&hostile("mismatched-tags.xml"), "f", &Limits::default()).unwrap();
    assert_eq!(feed.items.len(), 2);
    assert!(feed.items[0].title.starts_with("Sample & Title - 01"));
}

#[test]
fn other_documents_are_refused() {
    assert_eq!(
        parse(&hostile("not-a-feed.xml"), "f", &Limits::default()),
        Err(FeedError::NotAFeed)
    );
}

#[test]
fn deep_nesting_is_refused() {
    let depth = 100_000;
    let mut doc = String::from("<rss><channel><item>");
    doc.push_str(&"<x>".repeat(depth));
    doc.push_str(&"</x>".repeat(depth));
    doc.push_str("</item></channel></rss>");
    let limits = Limits::default();
    assert_eq!(
        parse(doc.as_bytes(), "f", &limits),
        Err(FeedError::TooDeep {
            limit: limits.max_depth
        })
    );
    let caps = format!(
        "<caps>{}{}</caps>",
        "<x>".repeat(depth),
        "</x>".repeat(depth)
    );
    assert!(matches!(
        parse_caps(caps.as_bytes(), &limits),
        Err(FeedError::TooDeep { .. })
    ));
}

#[test]
fn nesting_is_refused_exactly_past_the_limit() {
    let limits = Limits {
        max_depth: 6,
        ..Limits::default()
    };
    // `rss`, `channel` and `item` are three levels; `x` elements add the
    // rest.
    let feed = |levels: usize| {
        let extra = levels - 3;
        format!(
            "<rss><channel><item><title>Sample Title</title>{}{}</item></channel></rss>",
            "<x>".repeat(extra),
            "</x>".repeat(extra)
        )
    };
    assert!(parse(feed(6).as_bytes(), "f", &limits).is_ok());
    assert_eq!(
        parse(feed(7).as_bytes(), "f", &limits),
        Err(FeedError::TooDeep { limit: 6 })
    );
    let caps = |levels: usize| {
        format!(
            "<caps>{}{}</caps>",
            "<x>".repeat(levels - 1),
            "</x>".repeat(levels - 1)
        )
    };
    assert!(parse_caps(caps(6).as_bytes(), &limits).is_ok());
    assert!(matches!(
        parse_caps(caps(7).as_bytes(), &limits),
        Err(FeedError::TooDeep { limit: 6 })
    ));
}

#[test]
fn a_flood_of_magnet_attributes_stays_linear() {
    let hash = |i: u32| format!("{i:040x}");
    let mut attrs = String::new();
    for i in 1..=160_000 {
        let _ = write!(
            attrs,
            "<t:attr name=\"magneturl\" value=\"magnet:?xt=urn:btih:{}\"/>",
            hash(i)
        );
    }
    let doc =
        format!("<rss><channel><item><title>Sample Title</title>{attrs}</item></channel></rss>");
    let limits = Limits {
        max_document_bytes: 32 * 1024 * 1024,
        ..Limits::default()
    };
    let started = Instant::now();
    let feed = parse(doc.as_bytes(), "f", &limits).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    // The first `magneturl` is the one kept.
    let magnet = feed.items[0].magnet.as_ref().unwrap();
    assert_eq!(magnet.info_hashes().primary().to_string(), hash(1));
}

#[test]
fn titles_lose_escapes_and_bidi_controls() {
    let doc = "<rss><channel><title>Feed&#x1b;[2J</title><item>\
        <title>Sample&#x1b;[31m Title&#x202e;10v\u{200b}</title>\
        <category>Manga&#x7;</category><guid>id&#x202e;1</guid>\
        <t:attr name=\"extra\" value=\"a&#x1b;b\"/>\
        </item></channel></rss>";
    let feed = parse(doc.as_bytes(), "f", &Limits::default()).unwrap();
    assert_eq!(feed.title.as_deref(), Some("Feed [2J"));
    let item = &feed.items[0];
    assert_eq!(item.title, "Sample [31m Title10v");
    assert_eq!(item.categories, ["Manga"]);
    assert_eq!(item.guid.as_deref(), Some("id1"));
    assert_eq!(item.attributes, [("extra".to_owned(), "a b".to_owned())]);
}

#[test]
fn oversized_documents_are_refused_before_parsing() {
    let limits = Limits::default();
    let doc = vec![b' '; limits.max_document_bytes + 1];
    assert_eq!(
        parse(&doc, "f", &limits),
        Err(FeedError::TooLarge {
            size: limits.max_document_bytes + 1,
            limit: limits.max_document_bytes
        })
    );
    assert!(matches!(
        parse_caps(&doc, &limits),
        Err(FeedError::TooLarge { .. })
    ));
}

#[test]
fn a_ten_megabyte_title_is_cut_to_the_field_limit() {
    let limits = Limits {
        max_document_bytes: 16 * 1024 * 1024,
        ..Limits::default()
    };
    let title = "é".repeat(5 * 1024 * 1024);
    let doc = format!(
        "<rss><channel><item><title>{title}</title><link>https://files.example.org/1.torrent</link></item></channel></rss>"
    );
    assert!(doc.len() > 10 * 1024 * 1024);
    let started = Instant::now();
    let feed = parse(doc.as_bytes(), "f", &limits).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    let item = &feed.items[0];
    assert!(item.title.len() <= limits.max_field_bytes);
    assert!(item.title.len() > limits.max_field_bytes - 4);
    assert!(item.title.chars().all(|c| c == 'é'));
    assert_eq!(
        item.link.as_deref(),
        Some("https://files.example.org/1.torrent")
    );
    // The same document is refused whole under the default limits.
    assert!(matches!(
        parse(doc.as_bytes(), "f", &Limits::default()),
        Err(FeedError::TooLarge { .. })
    ));
}

#[test]
fn item_count_is_capped() {
    let limits = Limits {
        max_items: 10,
        ..Limits::default()
    };
    let item = "<item><title>Sample Title</title></item>";
    let doc = format!("<rss><channel>{}</channel></rss>", item.repeat(50));
    let feed = parse(doc.as_bytes(), "f", &limits).unwrap();
    assert_eq!(feed.items.len(), 10);
    assert!(feed.truncated);
    assert!(!feed.incomplete);
}

#[test]
fn attribute_count_is_capped() {
    let limits = Limits::default();
    let attrs = (0..1000).fold(String::new(), |mut s, i| {
        let _ = write!(s, "<t:attr name=\"extra{i}\" value=\"{i}\"/>");
        s
    });
    let doc =
        format!("<rss><channel><item><title>Sample Title</title>{attrs}</item></channel></rss>");
    let feed = parse(doc.as_bytes(), "f", &limits).unwrap();
    assert_eq!(feed.items[0].attributes.len(), limits.max_attributes);
}

#[test]
fn caps_category_count_is_capped() {
    let limits = Limits {
        max_items: 5,
        ..Limits::default()
    };
    let categories = (0..100).fold(String::new(), |mut s, i| {
        let _ = write!(
            s,
            "<category id=\"{i}\" name=\"Category {i}\"><subcat id=\"{i}0\" name=\"S\"/></category>"
        );
        s
    });
    let doc = format!("<caps><categories>{categories}</categories></caps>");
    let caps = parse_caps(doc.as_bytes(), &limits).unwrap();
    let total: usize = caps
        .categories
        .iter()
        .map(|c| 1 + c.subcategories.len())
        .sum();
    assert_eq!(total, 5);
    assert!(caps.truncated);
}

#[test]
fn every_hostile_fixture_parses_without_panicking() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hostile");
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let _ = parse(&bytes, "f", &Limits::default());
        let _ = parse_caps(&bytes, &Limits::default());
        // Every prefix too: a document cut anywhere must not panic.
        for end in (0..bytes.len()).step_by(7) {
            let _ = parse(&bytes[..end], "f", &Limits::default());
            let _ = parse_caps(&bytes[..end], &Limits::default());
        }
        seen += 1;
    }
    assert!(seen >= 5, "the hostile corpus is missing");
}
