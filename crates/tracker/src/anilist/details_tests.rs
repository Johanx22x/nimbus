// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The work page's reads against the local fake server, decoding the
//! hand-written responses in `fixtures/`. No live calls; every title,
//! name, text and id there is fictional.

use serde_json::Value;

use super::{catalog::IMAGE_HOSTS, details::*, *};
use crate::{
    AdultContent, CharacterRole, MediaFormat, PageRequest, RankKind, RankScope, Relation, Season,
    SeasonYear, SourceMaterial,
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

const FACTS_JSON: &str = include_str!("fixtures/facts.json");
const CHARACTERS_JSON: &str = include_str!("fixtures/characters.json");
const STAFF_JSON: &str = include_str!("fixtures/staff.json");
const EPISODE_TITLES_1: &str = include_str!("fixtures/episode-titles.json");
const EPISODES_1: &str = include_str!("fixtures/episodes-1.json");
const EPISODES_2: &str = include_str!("fixtures/episodes-2.json");

fn client(responses: Vec<Canned>) -> (Client, FakeServer) {
    let server = FakeServer::start(responses);
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    (Client::with_http(http), server)
}

fn sent(server: &FakeServer, i: usize) -> Value {
    serde_json::from_str(&server.requests()[i].body).unwrap()
}

fn img(path: &str) -> String {
    format!("https://{}/fictional/{path}", IMAGE_HOSTS[0])
}

fn facts(adult: AdultContent) -> (crate::WorkFacts, Value) {
    let (c, server) = client(vec![Canned::json(200, FACTS_JSON)]);
    let f = c
        .media_facts(None, MediaKind::Anime, RemoteId(5), adult)
        .unwrap();
    (f, sent(&server, 0))
}

#[test]
fn the_facts_query_asks_for_the_work_and_its_recommendations() {
    let (_, body) = facts(AdultContent::Exclude);
    assert_eq!(body["query"], FACTS);
    let v = &body["variables"];
    assert_eq!(v["id"], 5);
    assert_eq!(v["type"], "ANIME");
    assert_eq!(v["recPerPage"], RECOMMENDATIONS);
    assert_eq!(v["recSort"], serde_json::json!(["RATING_DESC", "ID"]));
}

#[test]
fn facts_are_read_from_the_recorded_response() {
    let (f, _) = facts(AdultContent::Exclude);
    assert_eq!(f.duration, Some(24));
    assert_eq!(f.source, Some(SourceMaterial::Manga));
    assert_eq!(f.mean_score, Some(85));
    assert_eq!(f.popularity, Some(124_792));
    assert_eq!(f.favourites, Some(3548));
    // The main animation studio, once; the other companies as producers;
    // one without an id cannot be linked and is left out.
    let studio = |id, name: &str| crate::Studio {
        id: crate::StudioId(id),
        name: name.into(),
    };
    assert_eq!(f.studios, vec![studio(41, "Hillside Works")]);
    assert_eq!(
        f.producers,
        vec![studio(42, "Mizuhara Film"), studio(43, "Kite Records")]
    );
}

#[test]
fn rankings_are_kept_best_first_and_unknown_ones_dropped() {
    let (f, _) = facts(AdultContent::Exclude);
    assert_eq!(
        f.rankings,
        vec![
            crate::Ranking {
                rank: 9,
                kind: RankKind::Rated,
                scope: RankScope::Year(2031),
            },
            crate::Ranking {
                rank: 12,
                kind: RankKind::Popular,
                scope: RankScope::Season(SeasonYear {
                    season: Season::Fall,
                    year: 2031,
                }),
            },
            crate::Ranking {
                rank: 75,
                kind: RankKind::Rated,
                scope: RankScope::AllTime,
            },
        ]
    );
}

#[test]
fn tags_are_sorted_and_spoilers_marked_and_adult_ones_follow_the_policy() {
    let (f, _) = facts(AdultContent::Exclude);
    let names: Vec<(&str, u8, bool)> = f
        .tags
        .iter()
        .map(|t| (t.name.as_str(), t.percent, t.spoiler))
        .collect();
    assert_eq!(
        names,
        vec![
            ("Coming of Age", 94, false),
            ("Kites", 88, false),
            ("Moving Away", 58, true),
            ("Last Summer", 52, true),
        ]
    );
    // Allowed, adult tags and tags that do not say are kept.
    let (f, _) = facts(AdultContent::Include);
    assert_eq!(f.tags.len(), 6);
}

#[test]
fn related_works_keep_their_relation_and_follow_the_adult_policy() {
    let (f, _) = facts(AdultContent::Exclude);
    let rel: Vec<(u64, Relation, Option<MediaFormat>, MediaKind)> = f
        .related
        .iter()
        .map(|r| {
            (
                r.card.media.id.0,
                r.relation,
                r.card.format,
                r.card.media.kind,
            )
        })
        .collect();
    assert_eq!(
        rel,
        vec![
            (
                51,
                Relation::Source,
                Some(MediaFormat::Manga),
                MediaKind::Manga
            ),
            (
                52,
                Relation::Sequel,
                Some(MediaFormat::Tv),
                MediaKind::Anime
            ),
            // An unknown relation reads as "other", not as a lost work.
            (
                54,
                Relation::Other,
                Some(MediaFormat::Ova),
                MediaKind::Anime
            ),
        ]
    );
    let source = &f.related[0].card;
    assert_eq!(source.media.start_year, Some(2027));
    assert_eq!(
        source
            .cover
            .extra_large
            .as_ref()
            .map(crate::ImageUrl::as_str),
        Some(img("51-xl.jpg").as_str())
    );
    let (f, _) = facts(AdultContent::Include);
    assert!(f.related.iter().any(|r| r.card.media.id.0 == 53));
}

#[test]
fn recommendations_leave_out_the_work_itself_and_unflagged_works() {
    let (f, _) = facts(AdultContent::Exclude);
    let ids: Vec<u64> = f.recommendations.iter().map(|c| c.media.id.0).collect();
    assert_eq!(ids, vec![61]);
    let (f, _) = facts(AdultContent::Include);
    let ids: Vec<u64> = f.recommendations.iter().map(|c| c.media.id.0).collect();
    assert_eq!(ids, vec![61, 62]);
}

#[test]
fn a_trailer_on_a_known_host_becomes_its_page_and_its_still_is_checked() {
    let (f, _) = facts(AdultContent::Exclude);
    let t = f.trailer.expect("a trailer");
    assert_eq!(t.url, "https://www.youtube.com/watch?v=Fict10nal_-x");
    // The still is on a host images may not come from.
    assert_eq!(t.thumbnail, None);
}

#[test]
fn a_trailer_elsewhere_or_with_an_odd_id_is_dropped() {
    let with = |site: &str, id: &str| {
        let mut v: Value = serde_json::from_str(FACTS_JSON).unwrap();
        v["data"]["Media"]["trailer"] = serde_json::json!({ "id": id, "site": site });
        let (c, _server) = client(vec![Canned::json(200, &v.to_string())]);
        c.media_facts(None, MediaKind::Anime, RemoteId(5), AdultContent::Exclude)
            .unwrap()
            .trailer
    };
    assert!(with("dailymotion", "x7abc").is_some());
    assert_eq!(with("elsewhere", "abc"), None);
    assert_eq!(with("youtube", "a/../b"), None);
    assert_eq!(with("youtube", "a?b=c"), None);
    assert_eq!(with("youtube", ""), None);
    assert_eq!(with("youtube", &"a".repeat(65)), None);
}

#[test]
fn facts_of_a_hidden_work_are_refused() {
    let mut v: Value = serde_json::from_str(FACTS_JSON).unwrap();
    v["data"]["Media"]["isAdult"] = Value::Null;
    let (c, _server) = client(vec![Canned::json(200, &v.to_string())]);
    assert_eq!(
        c.media_facts(None, MediaKind::Anime, RemoteId(5), AdultContent::Exclude),
        Err(Error::AdultHidden)
    );
    let (c, _server) = client(vec![Canned::json(200, r#"{"data":{"Media":null}}"#)]);
    assert_eq!(
        c.media_facts(None, MediaKind::Anime, RemoteId(5), AdultContent::Include),
        Err(Error::NotFound)
    );
}

#[test]
fn characters_come_with_their_voice_and_the_total() {
    let (c, server) = client(vec![Canned::json(200, CHARACTERS_JSON)]);
    let page = PageRequest {
        page: 2,
        per_page: 25,
    };
    let got = c
        .characters(None, MediaKind::Anime, RemoteId(5), page)
        .unwrap();
    let body = sent(&server, 0);
    assert_eq!(body["query"], CHARACTERS);
    assert_eq!(body["variables"]["page"], 2);
    assert_eq!(body["variables"]["perPage"], 25);
    assert_eq!(
        body["variables"]["sort"],
        serde_json::json!(["ROLE", "RELEVANCE", "ID"])
    );
    assert_eq!(got.total, Some(24));
    assert!(got.page.has_next);
    assert_eq!(got.page.page, 2);
    // A malformed edge is counted; one without a name is left out.
    assert_eq!(got.page.skipped, 1);
    assert_eq!(got.page.items.len(), 2);
    let hana = &got.page.items[0];
    assert_eq!(hana.character.name, "Hana Mizuno");
    assert_eq!(hana.character.native.as_deref(), Some("水野花"));
    assert_eq!(
        hana.character.image.as_ref().map(crate::ImageUrl::as_str),
        Some(img("c1001-m.jpg").as_str()),
        "the small portrait"
    );
    assert_eq!(hana.role, Some(CharacterRole::Main));
    let voice = hana.voice.as_ref().expect("a voice");
    assert_eq!(voice.actor.name, "Aoi Kanda");
    assert_eq!(voice.language.as_deref(), Some("Japanese"));
    assert_eq!(
        voice.actor.image.as_ref().map(crate::ImageUrl::as_str),
        Some(img("s2001-l.jpg").as_str()),
        "the large one when there is no small one"
    );
    let pine = &got.page.items[1];
    assert_eq!(pine.character.native, None, "the same name is not repeated");
    assert_eq!(pine.character.image, None, "an image elsewhere is dropped");
    assert_eq!(pine.voice, None);
    assert_eq!(pine.role, Some(CharacterRole::Background));
}

#[test]
fn staff_come_with_their_role() {
    let (c, server) = client(vec![Canned::json(200, STAFF_JSON)]);
    let got = c
        .staff(None, MediaKind::Manga, RemoteId(5), PageRequest::first(3))
        .unwrap();
    let body = sent(&server, 0);
    assert_eq!(body["query"], STAFF);
    assert_eq!(body["variables"]["type"], "MANGA");
    assert_eq!(got.total, Some(38));
    assert!(!got.page.has_next);
    let names: Vec<(&str, Option<&str>)> = got
        .page
        .items
        .iter()
        .map(|s| (s.person.name.as_str(), s.role.as_deref()))
        .collect();
    assert_eq!(
        names,
        vec![("Yuki Arai", Some("Director")), ("Mei Kono", None)]
    );
}

#[test]
fn a_bad_credit_page_is_refused_before_asking() {
    let (c, server) = client(vec![]);
    let zero = PageRequest {
        page: 0,
        per_page: 5,
    };
    assert!(matches!(
        c.characters(None, MediaKind::Anime, RemoteId(5), zero),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        c.staff(None, MediaKind::Anime, RemoteId(5), PageRequest::first(51)),
        Err(Error::Invalid(_))
    ));
    assert!(server.requests().is_empty());
}

#[test]
fn a_work_without_credits_has_none() {
    let (c, _server) = client(vec![Canned::json(
        200,
        r#"{"data":{"Media":{"characters":null}}}"#,
    )]);
    let got = c
        .characters(None, MediaKind::Manga, RemoteId(5), PageRequest::first(6))
        .unwrap();
    assert!(got.page.items.is_empty() && !got.page.has_next);
    assert_eq!(got.total, Some(0));
}

#[test]
fn episodes_merge_titles_and_airing_times_over_pages() {
    let (c, server) = client(vec![
        Canned::json(200, EPISODE_TITLES_1),
        Canned::json(200, EPISODES_1),
        Canned::json(200, EPISODES_2),
    ]);
    let got = c.episodes(None, RemoteId(5)).unwrap();
    assert_eq!(server.requests().len(), 3);
    assert_eq!(sent(&server, 0)["query"], EPISODE_TITLES);
    assert_eq!(sent(&server, 1)["query"], EPISODES);
    // The latest first, so a long runner keeps its latest episodes.
    assert_eq!(
        sent(&server, 1)["variables"]["sort"],
        serde_json::json!(["EPISODE_DESC"])
    );
    assert_eq!(sent(&server, 2)["variables"]["page"], 2);
    let rows: Vec<(u32, Option<&str>, Option<u64>)> = got
        .iter()
        .map(|e| (e.number, e.title.as_deref(), e.airing_at))
        .collect();
    // Episode 0, listed and scheduled, and a negative one are dropped.
    assert_eq!(
        rows,
        vec![
            (1, Some("The Pine That Eats Kites"), Some(1_949_000_000)),
            (2, Some("A Boy from the City"), Some(1_949_604_800)),
            (3, None, Some(1_950_209_600)),
        ]
    );
}

#[test]
fn episode_reads_stop_at_the_page_limit_keeping_the_latest() {
    // A long runner: every page has 50 more, counting down from 1200.
    let server = FakeServer::respond_with(move |req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        if body["query"] == EPISODE_TITLES {
            return Canned::json(200, r#"{"data":{"Media":{"streamingEpisodes":null}}}"#);
        }
        let page = body["variables"]["page"].as_u64().unwrap();
        let top = 1200 - (page - 1) * 50;
        let nodes: Vec<Value> = (0..50)
            .map(|i| serde_json::json!({ "episode": top - i, "airingAt": 1_900_000_000 + top - i }))
            .collect();
        let page = serde_json::json!({
            "data": { "Page": { "pageInfo": { "hasNextPage": true }, "airingSchedules": nodes } }
        });
        Canned::json(200, &page.to_string())
    });
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    let c = Client::with_http(http);
    let got = c.episodes(None, RemoteId(5)).unwrap();
    assert_eq!(server.requests().len(), MAX_EPISODE_PAGES as usize + 1);
    assert_eq!(got.len(), 500);
    assert_eq!(got.first().map(|e| e.number), Some(701));
    assert_eq!(got.last().map(|e| e.number), Some(1200));
}

#[test]
fn an_unknown_anime_has_no_episodes_to_read() {
    let (c, server) = client(vec![Canned::json(200, r#"{"data":{"Media":null}}"#)]);
    assert_eq!(c.episodes(None, RemoteId(5)), Err(Error::NotFound));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn the_work_page_queries_parse() {
    for (name, src) in QUERIES {
        assert!(src.starts_with("query "), "{name} reads only");
        assert!(!src.contains("reviews"), "{name}: nothing social");
        assert!(!src.contains("url"), "{name}: no streaming links");
    }
}

#[test]
fn past_the_episode_limit_the_latest_are_kept() {
    let titles: Vec<Value> = (1..=MAX_EPISODES as u64 + 100)
        .map(|n| serde_json::json!({ "title": format!("Episode {n} - Part {n}") }))
        .collect();
    let titles = serde_json::json!({ "data": { "Media": { "streamingEpisodes": titles } } });
    let (c, _) = client(vec![
        Canned::json(200, &titles.to_string()),
        Canned::json(200, EPISODES_2),
    ]);
    let got = c.episodes(None, RemoteId(5)).unwrap();
    assert_eq!(got.len(), MAX_EPISODES);
    assert_eq!(got.first().map(|e| e.number), Some(101));
    assert_eq!(
        got.last().map(|e| e.number),
        Some(u32::try_from(MAX_EPISODES).unwrap() + 100)
    );
}

#[test]
fn versions_are_read_for_one_page_of_ids_in_one_request() {
    let body = r#"{"data":{"Page":{"media":[
        {"id":3,"updatedAt":1900000100},
        {"id":4,"updatedAt":null},
        {"id":99,"updatedAt":1900000200},
        null
    ]}}}"#;
    let (c, server) = client(vec![Canned::json(200, body)]);
    let got = c
        .media_versions(None, MediaKind::Anime, &[RemoteId(3), RemoteId(4)])
        .unwrap();
    // An undated work and one not asked for are left out.
    assert_eq!(got, vec![(RemoteId(3), 1_900_000_100)]);
    let sent = sent(&server, 0);
    assert_eq!(sent["query"], VERSIONS);
    assert_eq!(sent["variables"]["ids"], serde_json::json!([3, 4]));
    assert_eq!(sent["variables"]["type"], "ANIME");
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn versions_ask_nothing_for_no_works_and_refuse_too_many() {
    let (c, server) = client(Vec::new());
    assert_eq!(c.media_versions(None, MediaKind::Manga, &[]).unwrap(), []);
    let many: Vec<RemoteId> = (0..=u64::from(crate::MAX_VERSION_IDS))
        .map(RemoteId)
        .collect();
    assert!(matches!(
        c.media_versions(None, MediaKind::Manga, &many),
        Err(Error::Invalid(_))
    ));
    assert!(server.requests().is_empty());
}
