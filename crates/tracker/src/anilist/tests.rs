// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Adapter tests against the local fake server. No live calls.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::*;
use crate::{
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

fn client(responses: Vec<Canned>) -> (Client, FakeServer) {
    let server = FakeServer::start(responses);
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    (Client::with_http(http), server)
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn token() -> AccessToken {
    AccessToken::parse("FICTIONAL-token-for-adapter-tests").unwrap()
}

fn sent(server: &FakeServer, i: usize) -> Value {
    serde_json::from_str(&server.requests()[i].body).unwrap()
}

fn media_json(id: u64, kind: &str) -> Value {
    json!({
        "id": id, "type": kind, "isAdult": false,
        "title": { "romaji": format!("Kyokou no Sakuhin {id}"), "english": format!("Fictional Work {id}"), "native": null },
        "synonyms": ["Another Fictional Name", null],
        "episodes": null, "chapters": 40, "volumes": 5,
        "startDate": { "year": 2031 }
    })
}

#[test]
fn authorize_url_encodes_everything() {
    let id = ClientId::parse("123").unwrap();
    assert_eq!(
        authorize_url(&id, "a+b/c="),
        "https://anilist.co/api/v2/oauth/authorize?client_id=123&response_type=token&state=a%2Bb%2Fc%3D"
    );
    let c = Client {
        clients: ClientIds {
            redirect: Some(id),
            pin: None,
        },
        ..client(vec![]).0
    };
    assert!(c.authorize_url(LoginFlow::Redirect, "s").is_some());
    assert_eq!(c.authorize_url(LoginFlow::Pin, "s"), None);
}

#[test]
fn client_id_is_digits() {
    assert!(ClientId::parse("12345").is_some());
    assert!(ClientId::parse(" 12345\n").is_some());
    assert!(ClientId::parse("").is_none());
    assert!(ClientId::parse("1&redirect_uri=x").is_none());
    assert!(ClientId::parse(&"1".repeat(33)).is_none());
}

#[test]
fn viewer_is_read_and_sends_the_query() {
    let (c, server) = client(vec![Canned::json(
        200,
        r#"{"data":{"Viewer":{"id":42,"name":"FictionalUser"}}}"#,
    )]);
    let v = c.viewer(&token()).unwrap();
    assert_eq!(
        v,
        Viewer {
            id: UserId(42),
            name: "FictionalUser".into(),
            display_adult: None,
            title_language: None,
            avatar: None,
        }
    );
    assert_eq!(sent(&server, 0)["query"], queries::VIEWER);
}

#[test]
fn the_viewer_name_is_made_safe_to_show() {
    let long = "N".repeat(MAX_NAME_CHARS + 10);
    let (c, _server) = client(vec![
        Canned::json(
            200,
            &json!({ "data": { "Viewer": { "id": 1, "name": "\u{202e}Fic\u{200b}tional\u{7}\nUser\u{3164}" } } })
                .to_string(),
        ),
        Canned::json(
            200,
            &json!({ "data": { "Viewer": { "id": 1, "name": long } } }).to_string(),
        ),
    ]);
    assert_eq!(c.viewer(&token()).unwrap().name, "Fictional User");
    assert_eq!(
        c.viewer(&token()).unwrap().name.chars().count(),
        MAX_NAME_CHARS
    );
}

#[test]
fn the_viewer_carries_the_accounts_adult_option_when_it_says() {
    let (c, _server) = client(vec![
        Canned::json(
            200,
            r#"{"data":{"Viewer":{"id":1,"name":"A","options":{"displayAdultContent":true}}}}"#,
        ),
        Canned::json(
            200,
            r#"{"data":{"Viewer":{"id":1,"name":"A","options":{"displayAdultContent":false}}}}"#,
        ),
        Canned::json(
            200,
            r#"{"data":{"Viewer":{"id":1,"name":"A","options":{"displayAdultContent":null}}}}"#,
        ),
        Canned::json(
            200,
            r#"{"data":{"Viewer":{"id":1,"name":"A","options":null}}}"#,
        ),
    ]);
    let read = |c: &Client| c.viewer(&token()).unwrap().display_adult;
    assert_eq!(read(&c), Some(true));
    assert_eq!(read(&c), Some(false));
    assert_eq!(read(&c), None);
    assert_eq!(read(&c), None);
}

#[test]
fn the_viewer_carries_the_accounts_title_language() {
    use crate::TitleLanguage::{English, Native, Romaji};
    let cases: [(&str, Option<crate::TitleLanguage>); 12] = [
        (r#""ROMAJI""#, Some(Romaji)),
        (r#""ENGLISH""#, Some(English)),
        (r#""NATIVE""#, Some(Native)),
        // Styled titles need other field arguments: the plain language.
        (r#""ROMAJI_STYLISED""#, Some(Romaji)),
        (r#""ENGLISH_STYLISED""#, Some(English)),
        (r#""NATIVE_STYLISED""#, Some(Native)),
        // A value added later, or one of another type, reads as unknown
        // and the rest of the viewer still reads.
        (r#""KLINGON""#, None),
        (r#""romaji""#, None),
        ("null", None),
        ("7", None),
        ("[\"NATIVE\"]", None),
        ("{\"name\":\"NATIVE\"}", None),
    ];
    for (value, want) in cases {
        let body = format!(
            r#"{{"data":{{"Viewer":{{"id":1,"name":"A","options":{{"displayAdultContent":true,"titleLanguage":{value}}}}}}}}}"#
        );
        let (c, _server) = client(vec![Canned::json(200, &body)]);
        let v = c.viewer(&token()).unwrap();
        assert_eq!(v.title_language, want, "{value}");
        assert_eq!(v.display_adult, Some(true), "{value}");
    }
    let (c, _server) = client(vec![Canned::json(
        200,
        r#"{"data":{"Viewer":{"id":1,"name":"A","options":{}}}}"#,
    )]);
    assert_eq!(c.viewer(&token()).unwrap().title_language, None);
}

#[test]
fn the_viewer_carries_the_accounts_avatar_when_it_has_one() {
    let host = catalog::IMAGE_HOSTS[0];
    let large = format!("https://{host}/fictional/avatar/large/a1.png");
    let medium = format!("https://{host}/fictional/avatar/medium/a1.png");
    let url = |s: &str| ImageUrl::parse(s, catalog::IMAGE_HOSTS);
    let cases: Vec<(Value, Option<ImageUrl>)> = vec![
        (json!({ "large": large, "medium": medium }), url(&large)),
        // The medium size stands in for a missing or refused large one.
        (json!({ "large": null, "medium": medium }), url(&medium)),
        (
            json!({ "large": "https://elsewhere.example.test/a.png", "medium": medium }),
            url(&medium),
        ),
        (json!({ "medium": medium }), url(&medium)),
        // No picture, or one of an unexpected shape: none, and the rest
        // of the viewer still reads.
        (json!({ "large": null, "medium": null }), None),
        (json!({}), None),
        (Value::Null, None),
        (json!({ "large": format!("http://{host}/a.png") }), None),
        (json!({ "large": 7, "medium": ["x"] }), None),
        (json!(large), None),
        (json!([large]), None),
    ];
    for (avatar, want) in cases {
        let body = json!({ "data": { "Viewer": {
            "id": 1, "name": "A", "options": { "displayAdultContent": true }, "avatar": avatar
        } } });
        let (c, _server) = client(vec![Canned::json(200, &body.to_string())]);
        let v = c.viewer(&token()).unwrap();
        assert_eq!(v.avatar, want, "{avatar}");
        assert_eq!((v.id, v.display_adult), (UserId(1), Some(true)), "{avatar}");
    }
    // The tracker's generic picture for an account without its own is
    // no picture, in either size; a picture of the account's own, in the
    // same folders, is kept.
    let generic = |size: &str| format!("https://{host}/file/cdn/user/avatar/{size}/default.png");
    let own =
        |size: &str| format!("https://{host}/file/cdn/user/avatar/{size}/b4242-Fict10nal.jpg");
    let cases: Vec<(Value, Option<ImageUrl>)> = vec![
        (
            json!({ "large": generic("large"), "medium": generic("medium") }),
            None,
        ),
        (json!({ "large": generic("large") }), None),
        (json!({ "medium": generic("medium") }), None),
        (
            json!({ "large": own("large"), "medium": own("medium") }),
            url(&own("large")),
        ),
        (
            json!({ "large": generic("large"), "medium": own("medium") }),
            url(&own("medium")),
        ),
        // Only the whole last segment counts.
        (
            json!({ "large": format!("https://{host}/a/not-default.png") }),
            url(&format!("https://{host}/a/not-default.png")),
        ),
        (
            json!({ "large": format!("https://{host}/default.png/a.png") }),
            url(&format!("https://{host}/default.png/a.png")),
        ),
    ];
    for (avatar, want) in cases {
        let body = json!({ "data": { "Viewer": { "id": 1, "name": "A", "avatar": avatar } } });
        let (c, _server) = client(vec![Canned::json(200, &body.to_string())]);
        assert_eq!(c.viewer(&token()).unwrap().avatar, want, "{avatar}");
    }
    // A response without the field at all, as older answers had.
    let (c, _server) = client(vec![Canned::json(
        200,
        r#"{"data":{"Viewer":{"id":1,"name":"A"}}}"#,
    )]);
    assert_eq!(c.viewer(&token()).unwrap().avatar, None);
}

#[test]
fn invalid_token_and_401_mean_log_in_again() {
    let (c, _s) = client(vec![
        Canned::json(
            400,
            r#"{"data":null,"errors":[{"message":"Invalid token","status":400}]}"#,
        ),
        Canned::json(
            401,
            r#"{"errors":[{"message":"Unauthorized.","status":401}],"data":{"Viewer":null}}"#,
        ),
        Canned::text(401, "<html>no</html>"),
        // A 200 with a null viewer is no session either.
        Canned::json(200, r#"{"data":{"Viewer":null}}"#),
    ]);
    for _ in 0..4 {
        assert_eq!(c.viewer(&token()), Err(Error::Unauthorized));
    }
}

#[test]
fn other_errors_map_by_status() {
    let (c, _s) = client(vec![
        Canned::json(
            404,
            r#"{"errors":[{"message":"Not Found.","status":404}],"data":{"Media":null}}"#,
        ),
        Canned::text(403, "<html>API disabled</html>"),
        Canned::json(
            403,
            r#"{"errors":[{"message":"The API is temporarily disabled","status":403}]}"#,
        ),
        Canned::text(502, "<html>bad gateway</html>"),
        Canned::json(200, r#"{"data":{"Media":{"id":"not a number"}}}"#),
        Canned::json(500, r#"{"errors":[{"message":"boom\nline","status":500}]}"#),
        Canned::json(503, r#"{"unexpected":true}"#),
    ]);
    let get = || c.media(None, MediaKind::Manga, RemoteId(1));
    assert_eq!(get(), Err(Error::NotFound));
    assert!(matches!(get(), Err(Error::Unavailable(_))));
    assert_eq!(
        get(),
        Err(Error::Unavailable("The API is temporarily disabled".into()))
    );
    assert!(matches!(get(), Err(Error::Server { status: 502, .. })));
    assert!(matches!(get(), Err(Error::Decode(_))));
    assert_eq!(
        get(),
        Err(Error::Server {
            status: 500,
            message: "boom line".into()
        })
    );
    assert!(matches!(get(), Err(Error::Server { status: 503, .. })));
}

#[test]
fn media_is_mapped() {
    let body = json!({ "data": { "Media": media_json(7, "MANGA") } }).to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let m = c.media(None, MediaKind::Manga, RemoteId(7)).unwrap();
    assert_eq!(m.id, RemoteId(7));
    assert_eq!(m.kind, MediaKind::Manga);
    assert_eq!(m.title.english.as_deref(), Some("Fictional Work 7"));
    assert_eq!(m.title.native, None);
    assert_eq!(m.synonyms, vec!["Another Fictional Name".to_owned()]);
    assert_eq!(
        (m.chapters, m.volumes, m.start_year),
        (Some(40), Some(5), Some(2031))
    );
    let req = sent(&server, 0);
    assert_eq!(req["variables"], json!({ "id": 7, "type": "MANGA" }));
    // No token, no header: public data.
    assert_eq!(server.requests()[0].header("authorization"), None);
}

#[test]
fn list_reads_every_group_once_and_skips_null_media() {
    let entry = |id: u64, status: &str, progress: u32, score: f64, updated: i64| {
        json!({
            "status": status, "progress": progress, "progressVolumes": 2,
            "score": score, "updatedAt": updated, "media": media_json(id, "MANGA")
        })
    };
    let body = json!({ "data": { "MediaListCollection": { "lists": [
        { "isCustomList": false, "entries": [
            entry(1, "CURRENT", 12, 85.0, 1_900_000_000),
            entry(2, "COMPLETED", 40, 0.0, 0),
            { "status": "CURRENT", "progress": 1, "media": null },
            null,
        ]},
        { "isCustomList": true, "entries": [
            entry(1, "CURRENT", 12, 85.0, 1_900_000_000),
            // Hidden from the status lists: only here.
            {
                "id": 5003, "status": "COMPLETED", "progress": 120, "progressVolumes": 12,
                "hiddenFromStatusLists": true,
                "customLists": { "Shelf A": true, "Shelf B": false },
                "media": media_json(3, "MANGA")
            },
        ]},
        null,
    ]}}})
    .to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let list = c.list(&token(), UserId(42), MediaKind::Manga).unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    let hidden = &list[2];
    assert_eq!(hidden.media.id, RemoteId(3));
    assert_eq!(hidden.entry_id, Some(EntryId(5003)));
    assert_eq!(hidden.status, ListStatus::Completed);
    assert!(hidden.hidden_from_status_lists);
    assert_eq!(hidden.custom_lists, vec!["Shelf A".to_owned()]);
    assert_eq!(list[0].media.id, RemoteId(1));
    assert_eq!(list[0].status, ListStatus::Current);
    assert_eq!(
        list[0].progress,
        Progress {
            count: 12,
            volumes: 2
        }
    );
    assert_eq!(list[0].score, Score::new(85));
    assert_eq!(
        list[0].updated_at,
        Some(UNIX_EPOCH + Duration::from_secs(1_900_000_000))
    );
    assert_eq!(list[1].score, None);
    assert_eq!(list[1].updated_at, None);
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "userId": 42, "type": "MANGA" })
    );
}

#[test]
fn an_unknown_status_is_a_decode_error() {
    let body = json!({ "data": { "MediaListCollection": { "lists": [
        { "isCustomList": false, "entries": [
            { "status": "SOMETHING_NEW", "progress": 1, "media": media_json(1, "ANIME") }
        ]}
    ]}}})
    .to_string();
    let (c, _s) = client(vec![Canned::json(200, &body)]);
    assert!(matches!(
        c.list(&token(), UserId(1), MediaKind::Anime),
        Err(Error::Decode(_))
    ));
}

#[test]
fn search_sends_bounded_text() {
    let body =
        json!({ "data": { "Page": { "media": [media_json(3, "ANIME"), null] } } }).to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let found = c.search(None, MediaKind::Anime, "  Fictional  ").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "search": "Fictional", "type": "ANIME", "perPage": SEARCH_RESULTS })
    );
    assert_eq!(
        c.search(None, MediaKind::Anime, "   "),
        Err(Error::Invalid("empty search"))
    );
    assert_eq!(
        c.search(None, MediaKind::Anime, &"x".repeat(MAX_SEARCH_LEN + 1)),
        Err(Error::Invalid("search text too long"))
    );
    assert_eq!(
        server.requests().len(),
        1,
        "refused searches must not be sent"
    );
}

#[test]
fn update_sends_only_what_changes() {
    let saved = |kind: &str| {
        json!({ "data": { "SaveMediaListEntry": {
            "status": "CURRENT", "progress": 5, "progressVolumes": 1, "score": null,
            "updatedAt": 1_900_000_100, "media": media_json(9, kind)
        }}})
        .to_string()
    };
    let (c, server) = client(vec![
        Canned::json(200, &saved("MANGA")),
        Canned::json(200, &saved("ANIME")),
        Canned::json(200, &saved("ANIME")),
    ]);
    let e = c
        .update_entry(
            &token(),
            &EntryUpdate {
                entry: None,
                kind: MediaKind::Manga,
                media: RemoteId(9),
                status: Some(ListStatus::Current),
                progress: Some(Progress {
                    count: 5,
                    volumes: 1,
                }),
            },
        )
        .unwrap();
    assert_eq!(
        e.progress,
        Progress {
            count: 5,
            volumes: 1
        }
    );
    assert_eq!(unix(e.updated_at.unwrap()), 1_900_000_100);
    let req = sent(&server, 0);
    assert_eq!(req["query"], queries::SAVE_ENTRY);
    assert_eq!(
        req["variables"],
        json!({ "mediaId": 9, "status": "CURRENT", "progress": 5, "progressVolumes": 1 })
    );
    assert!(server.requests()[0].header("authorization").is_some());

    // Anime: no volumes; status unchanged: not sent at all.
    let e = c
        .update_entry(
            &token(),
            &EntryUpdate {
                entry: None,
                kind: MediaKind::Anime,
                media: RemoteId(9),
                status: None,
                progress: Some(Progress {
                    count: 5,
                    volumes: 1,
                }),
            },
        )
        .unwrap();
    assert_eq!(e.progress.volumes, 0);
    assert_eq!(
        sent(&server, 1)["variables"],
        json!({ "mediaId": 9, "progress": 5 })
    );

    c.update_entry(
        &token(),
        &EntryUpdate {
            entry: None,
            kind: MediaKind::Anime,
            media: RemoteId(9),
            status: Some(ListStatus::Dropped),
            progress: None,
        },
    )
    .unwrap();
    assert_eq!(
        sent(&server, 2)["variables"],
        json!({ "mediaId": 9, "status": "DROPPED" })
    );

    let nothing = EntryUpdate {
        entry: None,
        kind: MediaKind::Anime,
        media: RemoteId(9),
        status: None,
        progress: None,
    };
    assert_eq!(
        c.update_entry(&token(), &nothing),
        Err(Error::Invalid("nothing to update"))
    );
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn scores_round_and_zero_is_none() {
    assert_eq!(score(0.0), None);
    assert_eq!(score(0.4), None);
    assert_eq!(score(84.6), Score::new(85));
    assert_eq!(score(100.0), Score::new(100));
    assert_eq!(score(101.0), None);
    assert_eq!(score(f64::NAN), None);
}

#[test]
fn every_status_round_trips() {
    for name in STATUS_NAMES {
        assert_eq!(status_name(parse_status(name).unwrap()), name);
    }
}

fn saved_json(id: u64, lists: &[&str]) -> String {
    let map: serde_json::Map<String, Value> = lists
        .iter()
        .map(|l| ((*l).to_owned(), json!(true)))
        .collect();
    json!({ "data": { "SaveMediaListEntry": {
        "id": 9000 + id, "status": "PLANNING", "progress": 0, "customLists": map,
        "media": media_json(id, "MANGA")
    }}})
    .to_string()
}

fn names_json(root: &str, anime: &[&str], manga: &[&str]) -> String {
    json!({ "data": { root: { "mediaListOptions": {
        "animeList": { "customLists": anime },
        "mangaList": { "customLists": manga },
    }}}})
    .to_string()
}

fn entry_json(id: u64, lists: &[&str]) -> String {
    let map: serde_json::Map<String, Value> = lists
        .iter()
        .map(|l| ((*l).to_owned(), json!(true)))
        .collect();
    json!({ "data": { "Media": { "mediaListEntry": {
        "id": 9000 + id, "status": "CURRENT", "progress": 4, "customLists": map,
        "media": media_json(id, "MANGA")
    }}}})
    .to_string()
}

const NOT_IN_LIST: &str = r#"{"data":{"Media":{"mediaListEntry":null}}}"#;

#[test]
fn the_entry_of_a_work_not_in_the_list_is_none() {
    let (c, server) = client(vec![
        Canned::json(200, NOT_IN_LIST),
        Canned::json(200, &entry_json(4, &["Shelf A"])),
        Canned::json(
            404,
            r#"{"errors":[{"message":"Not Found.","status":404}],"data":{"Media":null}}"#,
        ),
    ]);
    assert_eq!(
        c.entry(&token(), UserId(42), MediaKind::Manga, RemoteId(4)),
        Ok(None)
    );
    let e = c
        .entry(&token(), UserId(42), MediaKind::Manga, RemoteId(4))
        .unwrap()
        .unwrap();
    assert_eq!(e.entry_id, Some(EntryId(9004)));
    // An unknown work is an error, not "not in the list".
    assert_eq!(
        c.entry(&token(), UserId(42), MediaKind::Manga, RemoteId(4)),
        Err(Error::NotFound)
    );
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "mediaId": 4, "type": "MANGA" })
    );
}

#[test]
fn custom_list_names_are_read_per_kind() {
    let (c, _s) = client(vec![
        Canned::json(
            200,
            &names_json("Viewer", &["Watch Later"], &["Shelf A", "Shelf B"]),
        ),
        Canned::json(
            200,
            &names_json("Viewer", &["Watch Later"], &["Shelf A", "Shelf B"]),
        ),
    ]);
    assert_eq!(
        c.custom_lists(&token(), MediaKind::Manga).unwrap(),
        vec!["Shelf A".to_owned(), "Shelf B".to_owned()]
    );
    assert_eq!(
        c.custom_lists(&token(), MediaKind::Anime).unwrap(),
        vec!["Watch Later".to_owned()]
    );
}

#[test]
fn update_sends_the_entry_id_when_known() {
    let (c, server) = client(vec![Canned::json(200, &saved_json(9, &[]))]);
    c.update_entry(
        &token(),
        &EntryUpdate {
            entry: Some(EntryId(77)),
            kind: MediaKind::Manga,
            media: RemoteId(9),
            status: Some(ListStatus::Planning),
            progress: None,
        },
    )
    .unwrap();
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "id": 77, "mediaId": 9, "status": "PLANNING" })
    );
}

#[test]
fn capabilities_are_declared() {
    let (c, _s) = client(vec![]);
    let caps = c.capabilities();
    assert!(caps.custom_lists && caps.remove_entries);
}

#[test]
fn both_custom_list_shapes_are_read() {
    assert_eq!(
        enabled_lists(Some(json!({ "B": true, "A": true, "C": false }))),
        vec!["A".to_owned(), "B".to_owned()]
    );
    assert_eq!(
        enabled_lists(Some(json!([
            { "name": "B", "enabled": true },
            { "name": "C", "enabled": false }
        ]))),
        vec!["B".to_owned()]
    );
    assert_eq!(enabled_lists(Some(Value::Null)), Vec::<String>::new());
}

#[test]
fn list_entries_carry_the_works_art_and_bad_art_is_dropped() {
    let host = catalog::IMAGE_HOSTS[0];
    let with_art = |id: u64, cover: Value, banner: Value| {
        let mut m = media_json(id, "ANIME");
        m["coverImage"] = cover;
        m["bannerImage"] = banner;
        json!({ "status": "CURRENT", "progress": 1, "media": m })
    };
    let ok = format!("https://{host}/cover/1.jpg");
    let body = json!({ "data": { "MediaListCollection": { "lists": [
        { "isCustomList": false, "entries": [
            // Valid: the largest size wins.
            with_art(
                1,
                json!({ "extraLarge": ok, "large": format!("https://{host}/cover/1-small.jpg"),
                        "color": "#e4a15d" }),
                json!(format!("https://{host}/banner/1.jpg")),
            ),
            // The largest is off the allowlist: the next size is used.
            with_art(
                2,
                json!({ "extraLarge": "https://elsewhere.example.test/2.jpg",
                        "large": format!("https://{host}/cover/2.jpg"), "color": "e4a15d" }),
                json!("http://elsewhere.example.test/banner.jpg"),
            ),
            // Invalid in every way, and of the wrong shape.
            with_art(
                3,
                json!({ "extraLarge": "javascript:alert(1)", "large": 7, "color": 7 }),
                json!({ "not": "a string" }),
            ),
            with_art(4, json!("not an object"), json!(null)),
            // Missing.
            { "status": "PLANNING", "progress": 0, "media": media_json(5, "ANIME") },
        ]},
    ]}}})
    .to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    let list = c.list(&token(), UserId(1), MediaKind::Anime).unwrap();
    assert_eq!(list.len(), 5, "bad art loses no entry: {list:?}");
    let url = |s: &str| ImageUrl::parse(s, catalog::IMAGE_HOSTS);
    assert_eq!(list[0].cover, url(&ok));
    assert_eq!(list[0].banner, url(&format!("https://{host}/banner/1.jpg")));
    assert_eq!(list[1].cover, url(&format!("https://{host}/cover/2.jpg")));
    assert_eq!(list[1].banner, None);
    assert_eq!(list[0].cover_color, Some(crate::Rgb(0xe4, 0xa1, 0x5d)));
    assert_eq!(list[1].cover_color, None, "not a #rrggbb colour");
    for e in &list[2..] {
        assert_eq!((&e.cover, &e.banner), (&None, &None), "{:?}", e.media.id);
        assert_eq!(e.cover_color, None);
    }
    let query = sent(&server, 0)["query"].as_str().unwrap().to_owned();
    assert!(
        query.contains("coverImage { extraLarge large color } bannerImage"),
        "{query}"
    );
}

#[test]
fn a_saved_entry_keeps_its_art() {
    let host = catalog::IMAGE_HOSTS[0];
    let mut m = media_json(9, "MANGA");
    m["coverImage"] = json!({ "large": format!("https://{host}/cover/9.jpg") });
    let body = json!({ "data": { "SaveMediaListEntry": {
        "id": 77, "status": "CURRENT", "progress": 3, "media": m
    }}})
    .to_string();
    let (c, _s) = client(vec![Canned::json(200, &body)]);
    let saved = c
        .update_entry(
            &token(),
            &EntryUpdate {
                entry: None,
                kind: MediaKind::Manga,
                media: RemoteId(9),
                status: None,
                progress: Some(Progress {
                    count: 3,
                    volumes: 0,
                }),
            },
        )
        .unwrap();
    assert_eq!(
        saved.cover,
        ImageUrl::parse(&format!("https://{host}/cover/9.jpg"), catalog::IMAGE_HOSTS)
    );
    for q in [queries::ENTRY, queries::SAVE_ENTRY, queries::MEDIA_DETAILS] {
        assert!(
            q.contains("coverImage { extraLarge large color } bannerImage }"),
            "{q}"
        );
    }
}

fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn client_ids_fall_back_to_the_former_variable_names() {
    let [(_, former), (_, former_pin)] = FORMER_ENV;
    let all = [
        (ENV_CLIENT_ID, "111"),
        (ENV_PIN_CLIENT_ID, "222"),
        (former, "333"),
        (former_pin, "444"),
    ];
    let both = ClientIds::from_vars(&lookup(&all), [None; 2]);
    assert_eq!(both.redirect, ClientId::parse("111"), "the new name wins");
    assert_eq!(both.pin, ClientId::parse("222"));
    let old = ClientIds::from_vars(&lookup(&all[2..]), [None; 2]);
    assert_eq!(old.redirect, ClientId::parse("333"));
    assert_eq!(old.pin, ClientId::parse("444"));
    assert_eq!(
        ClientIds::from_vars(&|_| None, [None; 2]),
        ClientIds::default()
    );
}

#[test]
fn client_ids_compiled_in_are_the_default_and_the_environment_overrides_them() {
    let built_in = [Some("555"), Some("666")];
    let none = ClientIds::from_vars(&|_| None, built_in);
    assert_eq!(none.redirect, ClientId::parse("555"));
    assert_eq!(none.pin, ClientId::parse("666"));

    let set = [(ENV_CLIENT_ID, "111"), (ENV_PIN_CLIENT_ID, "222")];
    let overridden = ClientIds::from_vars(&lookup(&set), built_in);
    assert_eq!(overridden.redirect, ClientId::parse("111"));
    assert_eq!(overridden.pin, ClientId::parse("222"));

    let [(_, former), _] = FORMER_ENV;
    let old = ClientIds::from_vars(&lookup(&[(former, "333")]), built_in);
    assert_eq!(old.redirect, ClientId::parse("333"), "the former name too");
    assert_eq!(old.pin, ClientId::parse("666"));

    // A value that is not an id is ignored: the build's default stays.
    let bad = [(ENV_CLIENT_ID, "1&x=y"), (ENV_PIN_CLIENT_ID, "")];
    assert_eq!(ClientIds::from_vars(&lookup(&bad), built_in), none);
    // An empty or malformed default is no default.
    assert_eq!(
        ClientIds::from_vars(&|_| None, [Some(""), Some("12a")]),
        ClientIds::default()
    );
}

#[test]
fn the_build_check_takes_what_the_parser_takes() {
    for id in ["1", "0123", &"9".repeat(32)] {
        assert!(is_client_id(id), "{id}");
        assert!(ClientId::parse(id).is_some(), "{id}");
    }
    for id in ["", "12a", "1 2", "-1", &"9".repeat(33)] {
        assert!(!is_client_id(id), "{id}");
        assert!(ClientId::parse(id).is_none(), "{id}");
    }
}
