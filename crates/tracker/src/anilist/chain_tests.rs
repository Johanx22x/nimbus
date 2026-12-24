// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The season chain's reads against the local fake server: the
//! hand-written response in `fixtures/season-chain.json`, and a
//! fictional graph of works answered by id. No live calls.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{chain::*, *};
use crate::{
    AdultContent, MediaFormat, ReleaseStatus, Season, SeasonChain,
    chain::MAX_CHAIN_READS,
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

const CHAIN_JSON: &str = include_str!("fixtures/season-chain.json");
const NOT_FOUND: &str = r#"{"data":{"Media":null}}"#;

fn client_for(server: &FakeServer) -> Client {
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    Client::with_http(http)
}

fn asked_id(body: &str) -> u64 {
    let v: Value = serde_json::from_str(body).unwrap();
    v["variables"]["id"].as_u64().unwrap()
}

/// A TV season of `episodes`, finished, as the tracker writes it.
fn tv(id: u64, episodes: u32) -> Value {
    json!({
        "id": id, "type": "ANIME", "isAdult": false, "format": "TV", "episodes": episodes,
        "status": "FINISHED", "season": "WINTER", "seasonYear": 2030 + id,
    })
}

/// The answer for work `id` of a line of TV seasons `1..=last`, each
/// linked to the next both ways.
fn line_answer(id: u64, last: u64) -> String {
    if id == 0 || id > last {
        return NOT_FOUND.into();
    }
    let mut edges = Vec::new();
    if id > 1 {
        edges.push(json!({ "relationType": "PREQUEL", "node": tv(id - 1, 10) }));
    }
    if id < last {
        edges.push(json!({ "relationType": "SEQUEL", "node": tv(id + 1, 10) }));
    }
    let mut media = tv(id, 10);
    media["relations"] = json!({ "edges": edges });
    json!({ "data": { "Media": media } }).to_string()
}

fn line_server(last: u64) -> FakeServer {
    FakeServer::respond_with(move |req| Canned::json(200, &line_answer(asked_id(&req.body), last)))
}

#[test]
fn the_query_reads_one_anime_and_its_relations_only() {
    let server = FakeServer::start(vec![Canned::json(200, NOT_FOUND)]);
    let c = client_for(&server);
    assert_eq!(
        c.season_chain(None, RemoteId(7), AdultContent::Exclude),
        Err(Error::NotFound)
    );
    let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
    assert_eq!(body["query"], SEASON_CHAIN);
    assert_eq!(body["variables"], json!({ "id": 7 }));
    assert!(SEASON_CHAIN.starts_with("query "));
    assert!(SEASON_CHAIN.contains("type: ANIME"));
    for absent in ["title", "Image", "description", "url"] {
        assert!(!SEASON_CHAIN.contains(absent), "{absent}");
    }
}

#[test]
fn the_recorded_answer_keeps_only_anime_prequels_and_sequels() {
    let server = FakeServer::respond_with(|req| match asked_id(&req.body) {
        101 => Canned::json(200, CHAIN_JSON),
        102 => {
            let mut media = tv(102, 12);
            media["status"] = json!("RELEASING");
            media["relations"] =
                json!({ "edges": [{ "relationType": "PREQUEL", "node": tv(101, 24) }] });
            Canned::json(200, &json!({ "data": { "Media": media } }).to_string())
        }
        _ => Canned::json(200, NOT_FOUND),
    });
    let c = client_for(&server);
    let chain = c
        .season_chain(None, RemoteId(101), AdultContent::Exclude)
        .unwrap();
    // The start, then its TV sequel; the OVA and the sequel of an unknown
    // format beside them, unread. The manga, the side story, the work
    // itself, the edges without an id or a node, and the broken edge are
    // left out.
    let path: Vec<(u64, bool)> = chain
        .entries
        .iter()
        .map(|e| (e.work.id.0, e.counts))
        .collect();
    assert_eq!(path, vec![(101, true), (102, true)]);
    let extras: Vec<u64> = chain.extras.iter().map(|w| w.id.0).collect();
    assert_eq!(extras, vec![150, 152]);
    assert_eq!(server.requests().len(), 2);

    let first = &chain.entries[0].work;
    assert_eq!(first.format, Some(MediaFormat::Tv));
    assert_eq!(first.status, Some(ReleaseStatus::Finished));
    assert_eq!(first.episodes, Some(24));
    assert_eq!(first.season, Some(Season::Spring));
    assert_eq!(first.season_year, Some(2031));
    // Unknown values are unknown, not errors.
    let odd = &chain.extras[1];
    assert_eq!(
        (
            odd.format,
            odd.status,
            odd.episodes,
            odd.season,
            odd.season_year
        ),
        (None, None, None, None, None)
    );
    // Season 2 is still airing: everything after 24 is its.
    assert_eq!(chain.map_absolute(27), Some((RemoteId(102), 3)));
}

#[test]
fn a_chain_is_read_once_per_session_from_any_of_its_works() {
    let server = line_server(3);
    let c = client_for(&server);
    let first = c
        .season_chain(None, RemoteId(2), AdultContent::Exclude)
        .unwrap();
    assert_eq!(server.requests().len(), 3);
    for start in [1, 2, 3] {
        let again = c
            .season_chain(None, RemoteId(start), AdultContent::Exclude)
            .unwrap();
        assert_eq!(again.entries, first.entries);
    }
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn a_long_chain_takes_at_most_the_read_limit() {
    let server = line_server(40);
    let c = client_for(&server);
    let chain = c
        .season_chain(None, RemoteId(20), AdultContent::Exclude)
        .unwrap();
    assert_eq!(server.requests().len(), MAX_CHAIN_READS);
    assert!(chain.cut_before);
    assert_eq!(chain.map_absolute(1), None);
}

#[test]
fn a_failed_read_is_not_kept_and_is_asked_again() {
    let calls = Arc::new(Mutex::new(0_u32));
    let seen = calls.clone();
    let server = FakeServer::respond_with(move |req| {
        let mut n = seen.lock().unwrap();
        *n += 1;
        if *n == 2 {
            Canned::json(500, r#"{"errors":[{"message":"busy","status":500}]}"#)
        } else {
            Canned::json(200, &line_answer(asked_id(&req.body), 2))
        }
    });
    let c = client_for(&server);
    assert!(
        c.season_chain(None, RemoteId(1), AdultContent::Exclude)
            .is_err()
    );
    // Work 1 was kept; work 2 failed and is read again.
    let chain = c
        .season_chain(None, RemoteId(1), AdultContent::Exclude)
        .unwrap();
    assert_eq!(chain.entries.len(), 2);
    assert_eq!(*calls.lock().unwrap(), 3);
}

#[test]
fn the_cache_starts_over_when_full() {
    let server = line_server(1);
    let c = client_for(&server);
    for id in 0..MAX_CACHED_WORKS as u64 {
        c.chain_cache.lock().unwrap().insert(
            RemoteId(1000 + id),
            crate::ChainNode {
                work: crate::ChainWork {
                    id: RemoteId(1000 + id),
                    format: None,
                    status: None,
                    episodes: None,
                    season: None,
                    season_year: None,
                    adult: None,
                },
                prequels: Vec::new(),
                sequels: Vec::new(),
            },
        );
    }
    c.season_chain(None, RemoteId(1), AdultContent::Exclude)
        .unwrap();
    let cache = c.chain_cache.lock().unwrap();
    assert_eq!(cache.len(), 1);
    assert!(cache.contains_key(&RemoteId(1)));
}

#[test]
fn an_id_the_query_cannot_take_is_not_read_and_cuts_that_side() {
    let huge = u64::try_from(i32::MAX).unwrap() + 1;
    let server = FakeServer::respond_with(move |req| match asked_id(&req.body) {
        1 => {
            let mut media = tv(1, 12);
            media["relations"] =
                json!({ "edges": [{ "relationType": "SEQUEL", "node": tv(huge, 12) }] });
            Canned::json(200, &json!({ "data": { "Media": media } }).to_string())
        }
        _ => Canned::json(400, r#"{"errors":[{"message":"bad id","status":400}]}"#),
    });
    let c = client_for(&server);
    let chain = c
        .season_chain(None, RemoteId(1), AdultContent::Exclude)
        .unwrap();
    let path: Vec<u64> = chain.entries.iter().map(|e| e.work.id.0).collect();
    assert_eq!(path, vec![1, huge]);
    assert!(chain.cut_after);
    assert_eq!(server.requests().len(), 1);
    assert_eq!(
        c.season_chain(None, RemoteId(huge), AdultContent::Exclude),
        Err(Error::NotFound)
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn the_cache_never_shows_an_adult_work_to_a_call_that_leaves_them_out() {
    let adult = |id: u64| {
        let mut w = tv(id, 12);
        w["isAdult"] = json!(true);
        w
    };
    let server = FakeServer::respond_with(move |req| {
        let (mut media, edge) = match asked_id(&req.body) {
            1 => (
                tv(1, 12),
                json!({ "relationType": "SEQUEL", "node": adult(2) }),
            ),
            2 => (
                adult(2),
                json!({ "relationType": "PREQUEL", "node": tv(1, 12) }),
            ),
            _ => return Canned::json(200, NOT_FOUND),
        };
        media["relations"] = json!({ "edges": [edge] });
        Canned::json(200, &json!({ "data": { "Media": media } }).to_string())
    });
    let c = client_for(&server);
    let ids =
        |chain: &SeasonChain| -> Vec<u64> { chain.entries.iter().map(|e| e.work.id.0).collect() };
    let shown = c
        .season_chain(None, RemoteId(1), AdultContent::Include)
        .unwrap();
    assert_eq!(ids(&shown), vec![1, 2]);
    assert_eq!(shown.entries[1].work.adult, Some(true));
    assert_eq!(server.requests().len(), 2);
    // From the cache, for a session that leaves adult works out.
    let hidden = c
        .season_chain(None, RemoteId(1), AdultContent::Exclude)
        .unwrap();
    assert_eq!(ids(&hidden), vec![1]);
    assert_eq!(hidden.extras, Vec::new());
    assert!(hidden.cut_after);
    assert_eq!(
        c.season_chain(None, RemoteId(2), AdultContent::Exclude),
        Err(Error::NotFound)
    );
    assert_eq!(server.requests().len(), 2);
}
