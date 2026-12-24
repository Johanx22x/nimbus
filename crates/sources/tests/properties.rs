// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Property tests: generated feeds round-trip, and arbitrary input never
//! panics or breaks the limits.

use std::fmt::Write as _;

use domain::download::InfoHash;
use domain::magnet::Magnet;
use proptest::prelude::*;
use sources::Limits;
use sources::feed::{parse, parse_caps};
use sources::size::parse_size;
use sources::template::{ApiKey, TemplateValues, UrlTemplate};

/// Escapes text for an XML element or attribute.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Debug, Clone)]
struct Release {
    title: String,
    path: String,
    hash: [u8; 20],
    size: u64,
    seeders: u32,
    peers_extra: u32,
}

fn release() -> impl Strategy<Value = Release> {
    (
        // Fictional titles: words, punctuation and markup characters, with
        // no leading, trailing or doubled whitespace (titles are collapsed).
        "[A-Za-z0-9&<>\"'\u{e9}\u{3042}\\[\\]()-]{1,20}( [A-Za-z0-9&<>\\[\\]()-]{1,20}){0,5}",
        "[a-z0-9]{1,16}",
        any::<[u8; 20]>(),
        any::<u64>(),
        any::<u32>(),
        0u32..1000,
    )
        .prop_map(|(title, path, hash, size, seeders, peers_extra)| Release {
            title,
            path,
            hash,
            size,
            seeders,
            peers_extra,
        })
}

fn torznab(releases: &[Release]) -> String {
    let mut doc = String::from(
        "<?xml version=\"1.0\"?><rss version=\"2.0\" xmlns:torznab=\"https://example.org/ns\"><channel><title>Example Feed</title>",
    );
    for r in releases {
        let hash = InfoHash::V1(r.hash).to_string();
        let peers = u64::from(r.seeders) + u64::from(r.peers_extra);
        let _ = write!(
            doc,
            "<item><title>{}</title><enclosure url=\"https://files.example.org/{}.torrent\" type=\"application/x-bittorrent\"/>\
             <torznab:attr name=\"size\" value=\"{}\"/><torznab:attr name=\"seeders\" value=\"{}\"/>\
             <torznab:attr name=\"peers\" value=\"{peers}\"/><torznab:attr name=\"infohash\" value=\"{hash}\"/>\
             <torznab:attr name=\"magneturl\" value=\"magnet:?xt=urn:btih:{hash}&amp;dn={}\"/></item>",
            escape(&r.title),
            r.path,
            r.size,
            r.seeders,
            escape(&r.path),
        );
    }
    doc.push_str("</channel></rss>");
    doc
}

fn atom(releases: &[Release]) -> String {
    let mut doc =
        String::from("<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Example Feed</title>");
    for r in releases {
        let _ = write!(
            doc,
            "<entry><title>{}</title><id>urn:example:{}</id><updated>2026-03-01T00:00:00Z</updated>\
             <link rel=\"enclosure\" type=\"application/x-bittorrent\" href=\"https://files.example.org/{}.torrent\"/></entry>",
            escape(&r.title),
            r.path,
            r.path
        );
    }
    doc.push_str("</feed>");
    doc
}

proptest! {
    #[test]
    fn torznab_round_trips(releases in prop::collection::vec(release(), 0..20)) {
        let feed = parse(torznab(&releases).as_bytes(), "f", &Limits::default()).unwrap();
        prop_assert_eq!(feed.items.len(), releases.len());
        prop_assert!(!feed.incomplete);
        for (item, r) in feed.items.iter().zip(&releases) {
            prop_assert_eq!(&item.title, &r.title);
            let link = format!("https://files.example.org/{}.torrent", r.path);
            prop_assert_eq!(item.link.as_deref(), Some(link.as_str()));
            prop_assert_eq!(item.size, Some(r.size));
            prop_assert_eq!(item.seeders, Some(r.seeders));
            let peers = u64::from(r.seeders) + u64::from(r.peers_extra);
            let peers = u32::try_from(peers).unwrap_or(u32::MAX);
            prop_assert_eq!(item.leechers, Some(peers.saturating_sub(r.seeders)));
            prop_assert_eq!(item.infohash, Some(InfoHash::V1(r.hash)));
            let magnet = item.magnet.as_ref().unwrap();
            prop_assert_eq!(magnet.info_hashes().primary(), InfoHash::V1(r.hash));
            prop_assert_eq!(magnet.display_name(), Some(r.path.as_str()));
        }
    }

    #[test]
    fn atom_round_trips(releases in prop::collection::vec(release(), 0..20)) {
        let feed = parse(atom(&releases).as_bytes(), "f", &Limits::default()).unwrap();
        prop_assert_eq!(feed.items.len(), releases.len());
        for (item, r) in feed.items.iter().zip(&releases) {
            prop_assert_eq!(&item.title, &r.title);
            let guid = format!("urn:example:{}", r.path);
            prop_assert_eq!(item.guid.as_deref(), Some(guid.as_str()));
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..2048)) {
        let limits = Limits { max_field_bytes: 64, max_items: 8, ..Limits::default() };
        if let Ok(feed) = parse(&bytes, "f", &limits) {
            prop_assert!(feed.items.len() <= limits.max_items);
            for item in &feed.items {
                prop_assert!(item.title.len() <= limits.max_field_bytes);
                prop_assert!(item.categories.len() <= 16);
                prop_assert!(item.attributes.len() <= limits.max_attributes);
            }
        }
        let _ = parse_caps(&bytes, &limits);
    }

    #[test]
    fn xmlish_input_never_panics(
        parts in prop::collection::vec(
            prop_oneof![
                Just("<rss>"), Just("<channel>"), Just("<item>"), Just("</item>"),
                Just("<title>"), Just("</title>"), Just("<feed>"), Just("<entry>"),
                Just("<link href=\"https://a.example.org/\"/>"), Just("<torznab:attr name=\"size\" value=\"1 GB\"/>"),
                Just("<torznab:attr name=\"peers\" value=\"4294967295\"/>"), Just("<torznab:attr name=\"seeders\" value=\"5\"/>"),
                Just("<enclosure url=\"https://a.example.org/x\" length=\"1\"/>"), Just("&amp;"), Just("&#xD800;"),
                Just("&#0;"), Just("&undefined;"), Just("<![CDATA[x"), Just("]]>"), Just("<!DOCTYPE x [<!ENTITY a \"b\">]>"),
                Just("<caps>"), Just("<categories>"), Just("<category id=\"1\" name=\"A\">"), Just("<subcat id=\"2\"/>"),
                Just("</category>"), Just("text"), Just("\u{e9}"), Just("<"), Just(">"), Just("\""), Just("</"),
            ],
            0..80,
        )
    ) {
        let doc: String = parts.concat();
        let _ = parse(doc.as_bytes(), "f", &Limits::default());
        let _ = parse_caps(doc.as_bytes(), &Limits::default());
    }

    #[test]
    fn hashes_round_trip(bytes in any::<[u8; 20]>()) {
        let hash = InfoHash::V1(bytes);
        prop_assert_eq!(hash.to_string().parse::<InfoHash>().ok(), Some(hash));
        prop_assert_eq!(hash.to_string().to_uppercase().parse::<InfoHash>().ok(), Some(hash));
        let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}")).unwrap();
        prop_assert_eq!(magnet.info_hashes().primary(), hash);
    }

    #[test]
    fn magnet_parse_never_panics(text in "\\PC{0,200}") {
        let _ = Magnet::parse(&text);
        let _ = Magnet::parse(&format!("magnet:?{text}"));
        let _ = text.parse::<InfoHash>();
    }

    #[test]
    fn plain_sizes_round_trip(n in any::<u64>()) {
        prop_assert_eq!(parse_size(&n.to_string()), Some(n));
    }

    #[test]
    fn size_parse_never_panics(text in "\\PC{0,40}") {
        let _ = parse_size(&text);
    }

    #[test]
    fn template_values_stay_in_their_place(query in "\\PC{0,64}", category in "\\PC{0,16}") {
        let template = UrlTemplate::parse(
            "https://indexer.example.org/api?t=search&q={query}&cat={category}&apikey={apikey}",
        )
        .unwrap();
        let key = ApiKey::new("example-key").unwrap();
        let url = template
            .expand(&TemplateValues {
                query: Some(&query),
                category: Some(&category),
                api_key: Some(&key),
                ..TemplateValues::default()
            })
            .unwrap();
        let parsed = url::Url::parse(url.expose()).unwrap();
        prop_assert_eq!(parsed.host_str(), Some("indexer.example.org"));
        prop_assert_eq!(parsed.path(), "/api");
        prop_assert!(parsed.fragment().is_none());
        let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        let want = vec![
            ("t".to_owned(), "search".to_owned()),
            ("q".to_owned(), query.clone()),
            ("cat".to_owned(), category.clone()),
            ("apikey".to_owned(), "example-key".to_owned()),
        ];
        prop_assert_eq!(pairs, want);
        let shown = format!("{url:?}");
        prop_assert!(!shown.contains("example-key"));
    }

    /// A value can never change the path: whatever goes into a path
    /// segment stays that one segment, or the expansion is refused.
    #[test]
    fn path_values_never_change_the_path(query in "[./\\\\%a-z]{0,6}|\\PC{0,24}") {
        let template = UrlTemplate::parse("https://indexer.example.org/rss/{query}/feed?x=1")
            .unwrap();
        if let Ok(url) = template.expand(&TemplateValues {
            query: Some(&query),
            ..TemplateValues::default()
        }) {
            let parsed = url::Url::parse(url.expose()).unwrap();
            let segments: Vec<&str> = parsed.path_segments().unwrap().collect();
            prop_assert_eq!(segments.len(), 3, "{}", url.expose());
            prop_assert_eq!(segments[0], "rss");
            prop_assert_eq!(segments[2], "feed");
            prop_assert_eq!(parsed.query(), Some("x=1"));
            prop_assert!(parsed.fragment().is_none());
        } else {
            prop_assert!(query.chars().all(|c| c == '.'), "{:?} refused", query);
        }
    }

    #[test]
    fn template_parse_never_panics(text in "\\PC{0,120}") {
        let _ = UrlTemplate::parse(&text);
        let _ = UrlTemplate::parse(&format!("https://a.example.org/{text}"));
    }
}
