// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Entry saves and favourites against a canned server: every mutation's
//! variables, exactly. No live calls.

use serde_json::{Value, json};

use super::{edit::save_vars, *};
use crate::{
    EntryWrite, FormatScore, PartialDate, ScoreFormat,
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

fn client(responses: Vec<Canned>) -> (Client, FakeServer) {
    let server = FakeServer::start(responses);
    let http = Http::new(&server.url(), 30, test_settings(FakeClock::new()));
    (Client::with_http(http), server)
}

fn token() -> AccessToken {
    AccessToken::parse("FICTIONAL-token-for-edit-tests").unwrap()
}

fn sent(server: &FakeServer, i: usize) -> Value {
    serde_json::from_str(&server.requests()[i].body).unwrap()
}

fn vars(w: &EntryWrite) -> Value {
    Value::Object(save_vars(w).unwrap())
}

fn write(kind: MediaKind) -> EntryWrite {
    let mut w = EntryWrite::new(kind, RemoteId(9));
    w.entry = Some(EntryId(41));
    w
}

fn date(y: u16, m: Option<u8>, d: Option<u8>) -> PartialDate {
    PartialDate {
        year: Some(y),
        month: m,
        day: d,
    }
}

#[test]
fn every_field_goes_as_its_own_argument() {
    let mut w = write(MediaKind::Manga);
    w.status = Some(ListStatus::Completed);
    w.progress = Some(120);
    w.volumes = Some(12);
    w.score = Some(FormatScore::new(ScoreFormat::Point10Decimal, 85));
    w.account_format = Some(ScoreFormat::Point10Decimal);
    w.started = Some(Some(date(2026, Some(3), Some(14))));
    w.completed = Some(Some(date(2026, Some(12), None)));
    w.repeat = Some(2);
    w.notes = Some("line one\nline\ttwo".into());
    w.private = Some(true);
    w.hidden = Some(false);
    w.custom_lists = Some(vec!["———☆☆———".into(), "Shelf A".into()]);
    assert_eq!(
        vars(&w),
        json!({
            "id": 41, "mediaId": 9, "status": "COMPLETED", "progress": 120,
            "progressVolumes": 12, "score": 8.5,
            "startedAt": { "year": 2026, "month": 3, "day": 14 },
            "completedAt": { "year": 2026, "month": 12, "day": null },
            "repeat": 2, "notes": "line one\nline\ttwo", "private": true,
            "hiddenFromStatusLists": false,
            "customLists": ["———☆☆———", "Shelf A"]
        })
    );
}

#[test]
fn fields_left_alone_are_not_sent() {
    let mut w = write(MediaKind::Anime);
    w.notes = Some(String::new());
    assert_eq!(vars(&w), json!({ "id": 41, "mediaId": 9, "notes": "" }));
    let mut w = EntryWrite::new(MediaKind::Anime, RemoteId(9));
    w.private = Some(false);
    assert_eq!(vars(&w), json!({ "mediaId": 9, "private": false }));
}

#[test]
fn a_cleared_date_is_all_null_and_no_score_is_zero() {
    let mut w = write(MediaKind::Anime);
    w.started = Some(None);
    w.completed = Some(None);
    w.score = Some(None);
    assert_eq!(
        vars(&w),
        json!({
            "id": 41, "mediaId": 9, "score": 0,
            "startedAt": { "year": null, "month": null, "day": null },
            "completedAt": { "year": null, "month": null, "day": null }
        })
    );
}

#[test]
fn the_score_goes_in_the_accounts_format() {
    let cases = [
        (ScoreFormat::Point100, 850, json!(85.0)),
        (ScoreFormat::Point10Decimal, 5, json!(0.5)),
        (ScoreFormat::Point10, 70, json!(7.0)),
        (ScoreFormat::Point5, 40, json!(4.0)),
        (ScoreFormat::Point3, 30, json!(3.0)),
    ];
    for (format, tenths, want) in cases {
        let mut w = write(MediaKind::Anime);
        w.score = Some(FormatScore::new(format, tenths));
        w.account_format = Some(format);
        assert_eq!(vars(&w)["score"], want, "{format:?}");
        assert_eq!(vars(&w).get("scoreRaw"), None);
    }
}

#[test]
fn a_score_in_an_older_format_goes_raw() {
    // Picked as 4 stars, then the account moved to 100 points.
    let mut w = write(MediaKind::Anime);
    w.score = Some(FormatScore::new(ScoreFormat::Point5, 40));
    w.account_format = Some(ScoreFormat::Point100);
    assert_eq!(vars(&w), json!({ "id": 41, "mediaId": 9, "scoreRaw": 70 }));
    // And with the format not read yet.
    w.account_format = None;
    assert_eq!(vars(&w)["scoreRaw"], 70);
}

#[test]
fn thirty_long_list_names_go_as_they_are() {
    let names: Vec<String> = (0..30)
        .map(|i| format!("{i:02} ✦ a rather long and decorative list name ———☆☆——— ✦"))
        .collect();
    let mut w = write(MediaKind::Anime);
    w.custom_lists = Some(names.clone());
    assert_eq!(vars(&w)["customLists"], json!(names));
    // No lists at all leaves every list.
    w.custom_lists = Some(Vec::new());
    assert_eq!(vars(&w)["customLists"], json!([]));
}

#[test]
fn bad_writes_are_refused_before_sending() {
    let mut w = write(MediaKind::Anime);
    assert!(save_vars(&w).is_err(), "nothing to save");
    w.volumes = Some(1);
    assert!(save_vars(&w).is_err(), "volumes on an anime");
    let mut w = write(MediaKind::Anime);
    w.repeat = Some(1001);
    assert!(save_vars(&w).is_err());
    w.repeat = Some(1000);
    assert!(save_vars(&w).is_ok());
    let mut w = write(MediaKind::Anime);
    w.notes = Some("é".repeat(6001));
    assert!(save_vars(&w).is_err());
    w.notes = Some("é".repeat(6000));
    assert!(save_vars(&w).is_ok());
    let mut w = write(MediaKind::Anime);
    w.custom_lists = Some(vec!["Shelf".into(), "shelf".into()]);
    assert!(save_vars(&w).is_err(), "the same list twice");
    w.custom_lists = Some(vec![" ".into()]);
    assert!(save_vars(&w).is_err());
}

fn saved_body() -> String {
    json!({ "data": { "SaveMediaListEntry": {
        "id": 41, "status": "COMPLETED", "progress": 12, "progressVolumes": 0,
        "score": 85, "ownScore": 8.5, "updatedAt": 1_900_000_100, "notes": "n",
        "media": {
            "id": 9, "type": "ANIME", "isAdult": false,
            "title": { "romaji": "Kyokou", "english": null, "native": null },
            "episodes": 12
        }
    }}})
    .to_string()
}

#[test]
fn a_save_reads_back_both_scores() {
    let (c, server) = client(vec![Canned::json(200, &saved_body())]);
    let mut w = write(MediaKind::Anime);
    w.status = Some(ListStatus::Completed);
    let e = c.save_entry(&token(), &w).unwrap();
    assert_eq!(e.score.map(crate::Score::points), Some(85));
    assert_eq!(e.format_score, Some(85));
    let req = sent(&server, 0);
    assert_eq!(req["query"], queries::SAVE_ENTRY);
    assert_eq!(
        req["variables"],
        json!({ "id": 41, "mediaId": 9, "status": "COMPLETED" })
    );
}

fn favourite_body(on: bool) -> String {
    json!({ "data": { "Media": { "id": 9, "isFavourite": on, "isFavouriteBlocked": false } } })
        .to_string()
}

const TOGGLED: &str = r#"{"data":{"ToggleFavourite":{"anime":{"pageInfo":{"total":1}}}}}"#;

#[test]
fn a_favourite_already_as_asked_is_not_toggled() {
    let (c, server) = client(vec![Canned::json(200, &favourite_body(true))]);
    let f = c
        .set_favourite(&token(), MediaKind::Anime, RemoteId(9), true)
        .unwrap();
    assert!(f.on);
    assert_eq!(server.requests().len(), 1, "read only, never toggled");
    assert_eq!(sent(&server, 0)["query"], queries::FAVOURITE);
    assert_eq!(
        sent(&server, 0)["variables"],
        json!({ "id": 9, "type": "ANIME" })
    );
}

#[test]
fn a_favourite_is_toggled_once_and_read_back() {
    let (c, server) = client(vec![
        Canned::json(200, &favourite_body(false)),
        Canned::json(200, TOGGLED),
        Canned::json(200, &favourite_body(true)),
    ]);
    let f = c
        .set_favourite(&token(), MediaKind::Manga, RemoteId(9), true)
        .unwrap();
    assert!(f.on);
    assert_eq!(server.requests().len(), 3);
    assert_eq!(sent(&server, 1)["query"], queries::TOGGLE_FAVOURITE);
    assert_eq!(sent(&server, 1)["variables"], json!({ "mangaId": 9 }));
}

#[test]
fn a_toggle_undone_elsewhere_reports_the_state_now() {
    let (c, server) = client(vec![
        Canned::json(200, &favourite_body(true)),
        Canned::json(200, TOGGLED),
        Canned::json(200, &favourite_body(true)),
    ]);
    let f = c
        .set_favourite(&token(), MediaKind::Anime, RemoteId(9), false)
        .unwrap();
    assert!(f.on, "the caller sees it did not take");
    assert_eq!(server.requests().len(), 3, "toggled once, never again");
}

#[test]
fn a_blocked_work_is_not_toggled() {
    let body = json!({ "data": { "Media": {
        "id": 9, "isFavourite": false, "isFavouriteBlocked": true
    } } })
    .to_string();
    let (c, server) = client(vec![Canned::json(200, &body)]);
    assert!(
        c.set_favourite(&token(), MediaKind::Anime, RemoteId(9), true)
            .is_err()
    );
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn list_options_read_the_score_format() {
    let body = json!({ "data": { "Viewer": { "mediaListOptions": {
        "scoreFormat": "POINT_5", "rowOrder": "score",
        "animeList": { "sectionOrder": [], "splitCompletedSectionByFormat": false,
                       "customLists": ["A", "———☆☆———"], "advancedScoring": [],
                       "advancedScoringEnabled": false },
        "mangaList": { "sectionOrder": [], "splitCompletedSectionByFormat": false,
                       "customLists": [], "advancedScoring": [],
                       "advancedScoringEnabled": false }
    } } } })
    .to_string();
    let (c, _server) = client(vec![Canned::json(200, &body)]);
    let o = c.list_options(&token()).unwrap();
    assert_eq!(o.score_format, Some(ScoreFormat::Point5));
    assert_eq!(o.custom_lists[&MediaKind::Anime], ["A", "———☆☆———"]);
    assert_eq!(o.custom_lists[&MediaKind::Manga], Vec::<String>::new());
}
