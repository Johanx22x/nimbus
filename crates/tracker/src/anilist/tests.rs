// SPDX-FileCopyrightText: 2026 The Teno contributors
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
            name: "FictionalUser".into()
        }
    );
    assert_eq!(sent(&server, 0)["query"], queries::VIEWER);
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
fn create_keeps_a_list_made_on_the_site_meanwhile() {
    // The app last saw only "Shelf A"; meanwhile the user made "Made On
    // Site" on the tracker's site. The fresh read right before the write
    // must carry it into the new set.
    let (c, server) = client(vec![
        Canned::json(
            200,
            &names_json("Viewer", &[], &["Shelf A", "Made On Site"]),
        ),
        Canned::json(
            200,
            &names_json("UpdateUser", &[], &["Shelf A", "Made On Site", "Shelf New"]),
        ),
    ]);
    let names = c
        .create_custom_list(&token(), MediaKind::Manga, "  Shelf New ")
        .unwrap();
    assert_eq!(names.len(), 3);
    assert_eq!(sent(&server, 0)["query"], queries::CUSTOM_LISTS);
    let write = sent(&server, 1);
    assert_eq!(write["query"], queries::SET_CUSTOM_LISTS);
    assert_eq!(
        write["variables"],
        json!({ "manga": { "customLists": ["Shelf A", "Made On Site", "Shelf New"] } }),
        "only the manga options are sent, with every fresh name"
    );
}

#[test]
fn create_does_not_write_an_existing_name_or_a_bad_one() {
    let (c, server) = client(vec![Canned::json(
        200,
        &names_json("Viewer", &[], &["Shelf A"]),
    )]);
    assert_eq!(
        c.create_custom_list(&token(), MediaKind::Manga, "Shelf A")
            .unwrap(),
        vec!["Shelf A".to_owned()]
    );
    for bad in ["", "   ", "a\nb", &"x".repeat(crate::MAX_LIST_NAME + 1)] {
        assert_eq!(
            c.create_custom_list(&token(), MediaKind::Manga, bad),
            Err(Error::Invalid("not a valid list name"))
        );
    }
    assert_eq!(server.requests().len(), 1, "only the read was sent");
}

#[test]
fn a_write_the_tracker_did_not_keep_is_an_error() {
    let (c, _s) = client(vec![
        Canned::json(200, &names_json("Viewer", &[], &["Shelf A"])),
        Canned::json(200, &names_json("UpdateUser", &[], &["Shelf A"])),
    ]);
    assert!(matches!(
        c.create_custom_list(&token(), MediaKind::Manga, "Shelf New"),
        Err(Error::Decode(_))
    ));
}

#[test]
fn rename_moves_entries_then_deletes_the_old_list() {
    let list = json!({ "data": { "MediaListCollection": { "lists": [
        { "entries": [
            { "id": 9001, "status": "CURRENT", "progress": 1,
              "customLists": { "Old": true, "Other": true }, "media": media_json(1, "MANGA") },
            { "id": 9002, "status": "CURRENT", "progress": 1,
              "customLists": { "Old": false }, "media": media_json(2, "MANGA") },
        ]},
    ]}}})
    .to_string();
    let (c, server) = client(vec![
        // Fresh read: "Made On Site" appeared meanwhile.
        Canned::json(
            200,
            &names_json("Viewer", &[], &["Old", "Other", "Made On Site"]),
        ),
        Canned::json(
            200,
            &names_json("UpdateUser", &[], &["Old", "Other", "Made On Site", "New"]),
        ),
        Canned::json(200, &list),
        Canned::json(200, &saved_json(1, &["New", "Old", "Other"])),
        Canned::json(200, r#"{"data":{"DeleteCustomList":{"deleted":true}}}"#),
        Canned::json(
            200,
            &names_json("Viewer", &[], &["Other", "Made On Site", "New"]),
        ),
    ]);
    let names = c
        .rename_custom_list(&token(), UserId(42), MediaKind::Manga, "Old", "New", false)
        .unwrap();
    assert_eq!(names, vec!["Other", "Made On Site", "New"]);
    let reqs: Vec<Value> = (0..6).map(|i| sent(&server, i)).collect();
    assert_eq!(
        reqs[1]["variables"],
        json!({ "manga": { "customLists": ["Old", "Other", "Made On Site", "New"] } })
    );
    // Only the entry that was in "Old" is touched, by its own id.
    assert_eq!(reqs[3]["query"], queries::SAVE_ENTRY);
    assert_eq!(
        reqs[3]["variables"],
        json!({ "id": 9001, "mediaId": 1, "customLists": ["Old", "Other", "New"] })
    );
    assert_eq!(reqs[4]["query"], queries::DELETE_CUSTOM_LIST);
    assert_eq!(
        reqs[4]["variables"],
        json!({ "name": "Old", "type": "MANGA" })
    );
}

#[test]
fn rename_resumes_and_refuses_unknown_lists() {
    // "New" exists already (an earlier rename stopped): no set write.
    let empty_list = r#"{"data":{"MediaListCollection":{"lists":[]}}}"#;
    let (c, server) = client(vec![
        Canned::json(200, &names_json("Viewer", &[], &["Old", "New"])),
        Canned::json(200, empty_list),
        Canned::json(200, r#"{"data":{"DeleteCustomList":{"deleted":true}}}"#),
        Canned::json(200, &names_json("Viewer", &[], &["New"])),
        Canned::json(200, &names_json("Viewer", &[], &["Other"])),
    ]);
    c.rename_custom_list(&token(), UserId(42), MediaKind::Manga, "Old", "New", true)
        .unwrap();
    let queries_sent: Vec<Value> = (0..4).map(|i| sent(&server, i)["query"].clone()).collect();
    assert!(!queries_sent.contains(&json!(queries::SET_CUSTOM_LISTS)));
    assert_eq!(
        c.rename_custom_list(&token(), UserId(42), MediaKind::Manga, "Old", "New", true),
        Err(Error::NotFound)
    );
    assert_eq!(server.requests().len(), 5);
}

#[test]
fn delete_list_and_remove_entry() {
    let (c, server) = client(vec![
        Canned::json(200, r#"{"data":{"DeleteCustomList":{"deleted":true}}}"#),
        Canned::json(200, &entry_json(4, &[])),
        Canned::json(200, r#"{"data":{"DeleteMediaListEntry":{"deleted":true}}}"#),
        Canned::json(200, NOT_IN_LIST),
    ]);
    assert_eq!(
        c.delete_custom_list(&token(), MediaKind::Anime, "Watch Later"),
        Ok(true)
    );
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "name": "Watch Later", "type": "ANIME" })
    );
    assert_eq!(
        c.remove_entry(&token(), UserId(42), MediaKind::Manga, RemoteId(4)),
        Ok(true)
    );
    assert_eq!(sent(&server, 2)["query"], queries::DELETE_ENTRY);
    assert_eq!(sent(&server, 2)["variables"], json!({ "id": 9004 }));
    // Not in the list: nothing to delete, and no delete is sent.
    assert_eq!(
        c.remove_entry(&token(), UserId(42), MediaKind::Manga, RemoteId(4)),
        Ok(false)
    );
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn set_entry_lists_updates_or_adds_as_planned() {
    let (c, server) = client(vec![
        Canned::json(200, &entry_json(4, &["Shelf A"])),
        Canned::json(200, &saved_json(4, &["Shelf B"])),
        Canned::json(200, NOT_IN_LIST),
        Canned::json(200, &saved_json(5, &["Shelf A"])),
        Canned::json(200, &entry_json(6, &[])),
        Canned::json(200, &saved_json(6, &[])),
    ]);
    let lists = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let e = c
        .set_entry_lists(
            &token(),
            UserId(42),
            MediaKind::Manga,
            RemoteId(4),
            &lists(&["Shelf B"]),
        )
        .unwrap();
    assert_eq!(e.custom_lists, lists(&["Shelf B"]));
    assert_eq!(
        sent(&server, 1)["variables"],
        json!({ "id": 9004, "mediaId": 4, "customLists": ["Shelf B"] })
    );
    c.set_entry_lists(
        &token(),
        UserId(42),
        MediaKind::Manga,
        RemoteId(5),
        &lists(&["Shelf A", " Shelf A "]),
    )
    .unwrap();
    assert_eq!(
        sent(&server, 3)["variables"],
        json!({ "mediaId": 5, "status": "PLANNING", "customLists": ["Shelf A"] })
    );
    // The tracker answered with other lists than asked: an error.
    assert!(matches!(
        c.set_entry_lists(
            &token(),
            UserId(42),
            MediaKind::Manga,
            RemoteId(6),
            &lists(&["Shelf A"])
        ),
        Err(Error::Decode(_))
    ));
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
fn rename_onto_an_existing_list_is_a_conflict_not_a_merge() {
    let (c, server) = client(vec![
        Canned::json(200, &names_json("Viewer", &[], &["Old", "New"])),
        Canned::json(200, &names_json("Viewer", &[], &["Old", "new"])),
        Canned::json(200, &names_json("Viewer", &[], &["Old", "NEW"])),
    ]);
    let rename =
        |resume| c.rename_custom_list(&token(), UserId(42), MediaKind::Manga, "Old", "New", resume);
    let conflict = Err(Error::Conflict("a list with that name already exists"));
    // Exact name, not resuming.
    assert_eq!(rename(false), conflict);
    // Same name in another case, with or without resume.
    assert_eq!(rename(false), conflict);
    assert_eq!(rename(true), conflict);
    // Only the fresh reads went out: no write, no move, no delete.
    let sent_queries: Vec<Value> = (0..3).map(|i| sent(&server, i)["query"].clone()).collect();
    assert_eq!(sent_queries, vec![json!(queries::CUSTOM_LISTS); 3]);

    // A change of case only is refused before any request.
    assert_eq!(
        c.rename_custom_list(&token(), UserId(42), MediaKind::Manga, "Old", "OLD", false),
        Err(Error::Invalid(
            "a rename that only changes case is not supported"
        ))
    );
    assert_eq!(server.requests().len(), 3);
}
