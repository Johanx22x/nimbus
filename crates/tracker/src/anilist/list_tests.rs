// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! List-structure writes against a small fake of the tracker that keeps
//! state, so each check can be shown to catch the behaviour it guards
//! against ("quirks"). No live calls.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::{lists::ROUND_TRIP_FIELDS, *};
use crate::{
    ListOp, PlannedMutation, UnexpectedChange,
    http::tests::{FakeClock, test_settings},
    test_server::{Canned, FakeServer},
};

const TOKEN_TEXT: &str = "FICTIONAL-token-for-list-tests";

/// Tracker behaviours the checks must catch or tolerate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quirk {
    None,
    /// A field left out of an input object is reset.
    ResetOmitted,
    /// Names are kept in sorted order.
    SortNames,
    /// New names are stored in lower case.
    LowercaseNew,
    /// Writing one kind's options also changes the other kind.
    TouchOtherKind,
    /// Deleting a list deletes the entries in it.
    DeleteDropsEntries,
    /// Saving an entry's lists resets its progress.
    SaveResetsProgress,
    /// A new name also shows up in the other kind's section order.
    OtherKindSectionOrder,
}

#[derive(Clone, Debug)]
struct Work {
    media: u64,
    status: &'static str,
    progress: u32,
    lists: Vec<String>,
    /// Section scores set.
    advanced: bool,
}

struct Site {
    opts: Value,
    works: Vec<Work>,
    quirk: Quirk,
}

fn start_opts() -> Value {
    json!({
        "scoreFormat": "POINT_10_DECIMAL",
        "rowOrder": "score",
        "animeList": {
            "sectionOrder": ["Watching", "Watch Later"],
            "splitCompletedSectionByFormat": true,
            "customLists": ["Watch Later"],
            "advancedScoring": ["Story", "Art"],
            "advancedScoringEnabled": true
        },
        "mangaList": {
            "sectionOrder": ["Reading", "Shelf A", "Completed"],
            "splitCompletedSectionByFormat": false,
            "customLists": ["Shelf A", "Shelf B"],
            "advancedScoring": [],
            "advancedScoringEnabled": false
        }
    })
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

impl Site {
    fn new(quirk: Quirk) -> Self {
        let work = |media, status, progress, lists: &[&str]| Work {
            media,
            status,
            progress,
            lists: strings(lists),
            advanced: false,
        };
        Self {
            opts: start_opts(),
            works: vec![
                work(1, "CURRENT", 3, &["Shelf A"]),
                work(2, "COMPLETED", 40, &["Shelf A", "Shelf B"]),
                work(3, "PLANNING", 0, &[]),
            ],
            quirk,
        }
    }

    fn manga_names(&self) -> Vec<String> {
        lists::names(&self.opts, MediaKind::Manga)
    }

    fn entry_json(&self, w: &Work) -> Value {
        let mut map = Map::new();
        for n in self.manga_names() {
            map.insert(n.clone(), json!(w.lists.contains(&n)));
        }
        json!({
            "id": 9000 + w.media, "status": w.status, "progress": w.progress,
            "score": 70, "hiddenFromStatusLists": false, "customLists": map,
            "repeat": 1, "priority": 0, "private": false, "notes": format!("fictional note {}", w.media),
            "advancedScores": { "Story": if w.advanced { 80.0 } else { 0.0 } },
            "startedAt": { "year": 2031, "month": 4, "day": null },
            "completedAt": { "year": null, "month": null, "day": null },
            "media": {
                "id": w.media, "type": "MANGA", "isAdult": false,
                "title": { "romaji": format!("Kyokou {}", w.media), "english": null, "native": null },
                "synonyms": [], "episodes": null, "chapters": null, "volumes": null,
                "startDate": { "year": 2031 }
            }
        })
    }

    fn write_options(&mut self, var: &Value, key: &str) {
        let Some(input) = var.as_object() else { return };
        let target = self.opts[key].as_object_mut().unwrap();
        if self.quirk == Quirk::ResetOmitted {
            for f in ROUND_TRIP_FIELDS {
                if !input.contains_key(f) {
                    let reset = if target[f].is_boolean() {
                        json!(false)
                    } else {
                        json!([])
                    };
                    target.insert(f.into(), reset);
                }
            }
        }
        for (f, v) in input {
            let mut v = v.clone();
            if f == "customLists" {
                let old: Vec<Value> = target[f].as_array().cloned().unwrap_or_default();
                let mut names: Vec<String> = v
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_str().unwrap().to_owned())
                    .collect();
                if self.quirk == Quirk::LowercaseNew {
                    for n in &mut names {
                        if !old.contains(&json!(n)) {
                            *n = n.to_lowercase();
                        }
                    }
                }
                if self.quirk == Quirk::SortNames {
                    names.sort();
                }
                v = json!(names);
            }
            target.insert(f.clone(), v);
        }
        if self.quirk == Quirk::OtherKindSectionOrder && key == "mangaList" {
            let added: Vec<Value> = self.opts["mangaList"]["customLists"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|n| {
                    !start_opts()["mangaList"]["customLists"]
                        .as_array()
                        .unwrap()
                        .contains(n)
                })
                .cloned()
                .collect();
            let order = self.opts["animeList"]["sectionOrder"]
                .as_array_mut()
                .unwrap();
            order.extend(added);
        }
        if self.quirk == Quirk::TouchOtherKind && key == "mangaList" {
            self.opts["animeList"]["splitCompletedSectionByFormat"] = json!(false);
        }
    }

    fn answer(&mut self, body: &Value) -> Value {
        let q = body["query"].as_str().unwrap();
        let v = &body["variables"];
        if q == queries::LIST_OPTIONS {
            return json!({ "data": { "Viewer": { "mediaListOptions": self.opts } } });
        }
        if q == queries::SET_LIST_OPTIONS {
            self.write_options(&v["anime"], "animeList");
            self.write_options(&v["manga"], "mangaList");
            return json!({ "data": { "UpdateUser": { "mediaListOptions": self.opts } } });
        }
        if q == queries::LIST {
            let entries: Vec<Value> = if v["type"] == "MANGA" {
                self.works.iter().map(|w| self.entry_json(w)).collect()
            } else {
                vec![]
            };
            return json!({ "data": { "MediaListCollection": { "lists": [{ "entries": entries }] } } });
        }
        if q == queries::ENTRY {
            let found = self
                .works
                .iter()
                .find(|w| json!(w.media) == v["mediaId"])
                .map(|w| self.entry_json(w));
            return json!({ "data": { "Media": { "mediaListEntry": found } } });
        }
        if q == queries::SAVE_ENTRY {
            let media = v["mediaId"].as_u64().unwrap();
            if !self.works.iter().any(|w| w.media == media) {
                self.works.push(Work {
                    media,
                    status: "PLANNING",
                    progress: 0,
                    lists: vec![],
                    advanced: false,
                });
            }
            let quirk = self.quirk;
            let w = self.works.iter_mut().find(|w| w.media == media).unwrap();
            if let Some(l) = v["customLists"].as_array() {
                w.lists = l.iter().map(|n| n.as_str().unwrap().to_owned()).collect();
            }
            if quirk == Quirk::SaveResetsProgress {
                w.progress = 0;
            }
            let w = w.clone();
            return json!({ "data": { "SaveMediaListEntry": self.entry_json(&w) } });
        }
        if q == queries::DELETE_CUSTOM_LIST {
            let name = v["name"].as_str().unwrap().to_owned();
            let key = if v["type"] == "ANIME" {
                "animeList"
            } else {
                "mangaList"
            };
            for f in ["customLists", "sectionOrder"] {
                let kept: Vec<Value> = self.opts[key][f]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|n| n.as_str() != Some(&name))
                    .cloned()
                    .collect();
                self.opts[key][f] = json!(kept);
            }
            if self.quirk == Quirk::DeleteDropsEntries {
                self.works.retain(|w| !w.lists.contains(&name));
            }
            for w in &mut self.works {
                w.lists.retain(|l| *l != name);
            }
            return json!({ "data": { "DeleteCustomList": { "deleted": true } } });
        }
        if q == queries::DELETE_ENTRY {
            self.works.retain(|w| json!(9000 + w.media) != v["id"]);
            return json!({ "data": { "DeleteMediaListEntry": { "deleted": true } } });
        }
        json!({ "errors": [{ "message": "the fake does not know this query", "status": 400 }] })
    }
}

struct Fixture {
    client: Client,
    site: Arc<Mutex<Site>>,
    server: FakeServer,
}

impl Fixture {
    fn new(quirk: Quirk) -> Self {
        let site = Arc::new(Mutex::new(Site::new(quirk)));
        let shared = site.clone();
        let server = FakeServer::respond_with(move |req| {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let out = shared.lock().unwrap().answer(&body);
            let status = if out.get("errors").is_some() {
                400
            } else {
                200
            };
            Canned::json(status, &out.to_string())
        });
        let http = Http::new(&server.url(), 1000, test_settings(FakeClock::new()));
        Self {
            client: Client::with_http(http),
            site,
            server,
        }
    }

    /// The mutations sent so far, as planned mutations.
    fn mutations(&self) -> Vec<PlannedMutation> {
        self.server
            .requests()
            .iter()
            .map(|r| serde_json::from_str::<Value>(&r.body).unwrap())
            .filter(|b| b["query"].as_str().unwrap().starts_with("mutation"))
            .map(|b| PlannedMutation {
                operation: operation_of(b["query"].as_str().unwrap()),
                document: b["query"].as_str().unwrap().to_owned(),
                variables: b["variables"].clone(),
            })
            .collect()
    }

    fn opts(&self) -> Value {
        self.site.lock().unwrap().opts.clone()
    }

    fn lists_of(&self, media: u64) -> Option<Vec<String>> {
        let site = self.site.lock().unwrap();
        site.works
            .iter()
            .find(|w| w.media == media)
            .map(|w| w.lists.clone())
    }
}

fn operation_of(doc: &str) -> String {
    for (doc_const, op) in [
        (queries::SET_LIST_OPTIONS, "UpdateUser"),
        (queries::SAVE_ENTRY, "SaveMediaListEntry"),
        (queries::DELETE_CUSTOM_LIST, "DeleteCustomList"),
        (queries::DELETE_ENTRY, "DeleteMediaListEntry"),
    ] {
        if doc == doc_const {
            return op.into();
        }
    }
    panic!("unknown mutation {doc}")
}

fn token() -> AccessToken {
    AccessToken::parse(TOKEN_TEXT).unwrap()
}

const MANGA: MediaKind = MediaKind::Manga;
const ME: UserId = UserId(42);

fn unexpected(e: Error) -> UnexpectedChange {
    match e {
        Error::UnexpectedChange(c) => *c,
        other => panic!("expected UnexpectedChange, got {other:?}"),
    }
}

#[test]
fn create_sends_every_option_of_both_kinds_as_read() {
    // On a tracker that resets what it is not sent, only a whole round
    // trip keeps the other settings.
    let f = Fixture::new(Quirk::ResetOmitted);
    let names = f
        .client
        .create_custom_list(&token(), MANGA, "Shelf C")
        .unwrap();
    assert_eq!(names, strings(&["Shelf A", "Shelf B", "Shelf C"]));
    let mut want = start_opts();
    want["mangaList"]["customLists"] = json!(["Shelf A", "Shelf B", "Shelf C"]);
    assert_eq!(f.opts(), want, "nothing but the names changed");
    let sent = f.mutations();
    assert_eq!(sent.len(), 1);
    for var in ["anime", "manga"] {
        let fields: Vec<&String> = sent[0].variables[var].as_object().unwrap().keys().collect();
        assert_eq!(fields.len(), ROUND_TRIP_FIELDS.len(), "{var}: {fields:?}");
    }
    assert_eq!(sent[0].variables["anime"], start_opts()["animeList"]);
}

#[test]
fn a_write_that_changes_anything_else_stops_with_both_states() {
    let f = Fixture::new(Quirk::TouchOtherKind);
    let c = unexpected(
        f.client
            .create_custom_list(&token(), MANGA, "Shelf C")
            .unwrap_err(),
    );
    assert_eq!(c.operation, "UpdateUser");
    assert_eq!(
        c.differences,
        vec!["animeList.splitCompletedSectionByFormat: true -> false"]
    );
    assert_eq!(c.before, start_opts());
    assert_eq!(c.after, f.opts());
    // Nothing was undone: one write only.
    assert_eq!(f.mutations().len(), 1);
}

#[test]
fn the_tracker_may_keep_its_own_order_of_names() {
    let f = Fixture::new(Quirk::SortNames);
    f.client
        .create_custom_list(&token(), MANGA, "Shelf 0")
        .unwrap();
}

#[test]
fn a_name_the_tracker_altered_is_an_error() {
    let f = Fixture::new(Quirk::LowercaseNew);
    assert_eq!(
        f.client.create_custom_list(&token(), MANGA, "Shelf C"),
        Err(Error::NameAltered {
            sent: "Shelf C".into(),
            stored: Some("shelf c".into()),
        })
    );
}

#[test]
fn create_refuses_bad_names_and_case_duplicates_before_writing() {
    let f = Fixture::new(Quirk::None);
    for bad in [
        "",
        " Shelf C",
        "Shelf C ",
        "a\nb",
        &"x".repeat(crate::MAX_LIST_NAME + 1),
    ] {
        assert_eq!(
            f.client.create_custom_list(&token(), MANGA, bad),
            Err(Error::Invalid("not a valid list name")),
            "{bad:?}"
        );
    }
    for taken in ["Shelf A", "shelf a", "SHELF B"] {
        assert_eq!(
            f.client.create_custom_list(&token(), MANGA, taken),
            Err(Error::Conflict("a list with that name already exists")),
            "{taken:?}"
        );
    }
    assert_eq!(f.mutations(), vec![]);
}

#[test]
fn delete_keeps_entries_and_allows_its_name_to_leave_the_section_order() {
    let f = Fixture::new(Quirk::None);
    assert_eq!(
        f.client.delete_custom_list(&token(), ME, MANGA, "Shelf A"),
        Ok(true)
    );
    assert_eq!(f.lists_of(1), Some(vec![]));
    assert_eq!(f.lists_of(2), Some(strings(&["Shelf B"])));
    // A list that is not there: nothing sent.
    assert_eq!(
        f.client.delete_custom_list(&token(), ME, MANGA, "Shelf Z"),
        Ok(false)
    );
    assert_eq!(f.mutations().len(), 1);
}

#[test]
fn a_delete_that_takes_entries_with_it_is_reported() {
    let f = Fixture::new(Quirk::DeleteDropsEntries);
    let c = unexpected(
        f.client
            .delete_custom_list(&token(), ME, MANGA, "Shelf B")
            .unwrap_err(),
    );
    assert_eq!(c.operation, "DeleteCustomList");
    assert_eq!(c.differences, vec!["work 2 is gone from the list"]);
    assert_eq!(c.before.as_array().unwrap().len(), 3);
    assert_eq!(c.after.as_array().unwrap().len(), 2);
}

#[test]
fn rename_moves_entries_and_keeps_every_other_setting() {
    let f = Fixture::new(Quirk::ResetOmitted);
    let names = f
        .client
        .rename_custom_list(&token(), ME, MANGA, "Shelf A", "Shelf Z", false)
        .unwrap();
    assert_eq!(names, strings(&["Shelf B", "Shelf Z"]));
    assert_eq!(f.lists_of(1), Some(strings(&["Shelf Z"])));
    assert_eq!(f.lists_of(2), Some(strings(&["Shelf B", "Shelf Z"])));
    assert_eq!(f.lists_of(3), Some(vec![]));
    let opts = f.opts();
    assert_eq!(opts["animeList"], start_opts()["animeList"]);
    assert_eq!(
        opts["mangaList"]["sectionOrder"],
        json!(["Reading", "Completed"])
    );
    let sent_ops: Vec<String> = f.mutations().into_iter().map(|m| m.operation).collect();
    assert_eq!(
        sent_ops,
        [
            "UpdateUser",
            "SaveMediaListEntry",
            "SaveMediaListEntry",
            "DeleteCustomList"
        ]
    );
}

#[test]
fn a_rename_stops_before_the_delete_when_a_move_changes_an_entry() {
    let f = Fixture::new(Quirk::SaveResetsProgress);
    let c = unexpected(
        f.client
            .rename_custom_list(&token(), ME, MANGA, "Shelf A", "Shelf Z", false)
            .unwrap_err(),
    );
    assert_eq!(c.operation, "SaveMediaListEntry");
    // The old list is still there: nothing is lost, and a resume can
    // finish once the user has looked.
    assert!(
        f.site
            .lock()
            .unwrap()
            .manga_names()
            .contains(&"Shelf A".to_owned())
    );
    let sent_ops: Vec<String> = f.mutations().into_iter().map(|m| m.operation).collect();
    assert_eq!(sent_ops, ["UpdateUser", "SaveMediaListEntry"]);
}

#[test]
fn rename_onto_an_existing_list_is_a_conflict_and_resume_finishes() {
    let f = Fixture::new(Quirk::None);
    let rename = |to: &str, resume| {
        f.client
            .rename_custom_list(&token(), ME, MANGA, "Shelf A", to, resume)
    };
    let conflict = Err(Error::Conflict("a list with that name already exists"));
    assert_eq!(rename("Shelf B", false), conflict);
    assert_eq!(rename("shelf b", false), conflict);
    assert_eq!(
        rename("shelf b", true),
        conflict,
        "only an exact name resumes"
    );
    assert_eq!(
        rename("SHELF A", false),
        Err(Error::Invalid(
            "a rename that only changes case is not supported"
        ))
    );
    assert_eq!(f.mutations(), vec![]);
    // Resuming onto the exact name merges as asked.
    assert_eq!(rename("Shelf B", true), Ok(strings(&["Shelf B"])));
    assert_eq!(f.lists_of(1), Some(strings(&["Shelf B"])));
    assert_eq!(
        f.client
            .rename_custom_list(&token(), ME, MANGA, "Shelf A", "Shelf Q", true),
        Err(Error::NotFound)
    );
}

#[test]
fn set_entry_lists_checks_names_and_the_saved_entry() {
    let f = Fixture::new(Quirk::None);
    let set = |media, lists: &[&str]| {
        f.client
            .set_entry_lists(&token(), ME, MANGA, RemoteId(media), &strings(lists))
    };
    assert_eq!(
        set(1, &["Shelf Q"]),
        Err(Error::NotFound),
        "no list is made"
    );
    assert_eq!(set(1, &["shelf b"]), Err(Error::NotFound));
    assert_eq!(
        set(1, &["Shelf A", "shelf a"]),
        Err(Error::Invalid("the same list is named twice"))
    );
    assert_eq!(f.mutations(), vec![]);
    let e = set(1, &["Shelf B"]).unwrap();
    assert_eq!(e.custom_lists, strings(&["Shelf B"]));
    assert_eq!(
        f.mutations()[0].variables,
        json!({ "id": 9001, "mediaId": 1, "customLists": ["Shelf B"] })
    );
    // Not in the list yet: added as planned.
    set(7, &["Shelf A"]).unwrap();
    assert_eq!(
        f.mutations()[1].variables,
        json!({ "mediaId": 7, "status": "PLANNING", "customLists": ["Shelf A"] })
    );

    let resets = Fixture::new(Quirk::SaveResetsProgress);
    let c = unexpected(
        resets
            .client
            .set_entry_lists(&token(), ME, MANGA, RemoteId(1), &strings(&["Shelf B"]))
            .unwrap_err(),
    );
    assert_eq!(
        c.differences,
        vec!["work 1: status, progress, score or visibility changed"]
    );
}

#[test]
fn a_dry_run_sends_nothing_and_lists_exactly_what_a_run_sends() {
    let ops = [
        ListOp::CreateList {
            kind: MANGA,
            name: "Shelf C".into(),
        },
        ListOp::RenameList {
            kind: MANGA,
            from: "Shelf A".into(),
            to: "Shelf Z".into(),
            resume: false,
        },
        ListOp::SetEntryLists {
            kind: MANGA,
            media: RemoteId(3),
            lists: strings(&["Shelf B"]),
        },
        ListOp::DeleteList {
            kind: MANGA,
            name: "Shelf B".into(),
        },
        ListOp::RemoveEntry {
            kind: MANGA,
            media: RemoteId(2),
        },
    ];
    for op in &ops {
        let f = Fixture::new(Quirk::None);
        let planned = f.client.dry_run(&token(), ME, op).unwrap();
        assert_eq!(f.mutations(), vec![], "{op:?}: a dry run wrote");
        assert_eq!(f.opts(), start_opts());
        let shown = serde_json::to_string(&planned).unwrap();
        assert!(!shown.contains(TOKEN_TEXT), "the token is in a dry run");
        assert!(!planned.is_empty(), "{op:?}");
        {
            match op {
                ListOp::CreateList { kind, name } => {
                    f.client.create_custom_list(&token(), *kind, name).map(drop)
                }
                ListOp::RenameList {
                    kind,
                    from,
                    to,
                    resume,
                } => f
                    .client
                    .rename_custom_list(&token(), ME, *kind, from, to, *resume)
                    .map(drop),
                ListOp::SetEntryLists { kind, media, lists } => f
                    .client
                    .set_entry_lists(&token(), ME, *kind, *media, lists)
                    .map(drop),
                ListOp::DeleteList { kind, name } => f
                    .client
                    .delete_custom_list(&token(), ME, *kind, name)
                    .map(drop),
                ListOp::RemoveEntry { kind, media } => {
                    f.client.remove_entry(&token(), ME, *kind, *media).map(drop)
                }
            }
            .unwrap();
        }
        assert_eq!(f.mutations(), planned, "{op:?}: the run sent other writes");
    }
}

#[test]
fn the_section_order_tolerance_is_only_for_the_changed_kind() {
    let f = Fixture::new(Quirk::OtherKindSectionOrder);
    let c = unexpected(
        f.client
            .create_custom_list(&token(), MANGA, "Shelf C")
            .unwrap_err(),
    );
    assert_eq!(
        c.differences,
        vec![
            r#"animeList.sectionOrder: ["Watching","Watch Later"] -> ["Watching","Watch Later","Shelf C"]"#
        ]
    );
}

#[test]
fn delete_refuses_a_name_another_list_has_in_another_case() {
    let f = Fixture::new(Quirk::None);
    f.site.lock().unwrap().opts["mangaList"]["customLists"] = json!(["Shelf A", "shelf a"]);
    let refused = Err(Error::Conflict(
        "another list has the same name in another case",
    ));
    assert_eq!(
        f.client.delete_custom_list(&token(), ME, MANGA, "Shelf A"),
        refused
    );
    let op = ListOp::DeleteList {
        kind: MANGA,
        name: "Shelf A".into(),
    };
    assert_eq!(
        f.client.dry_run(&token(), ME, &op),
        refused.map(|_: bool| vec![])
    );
    assert_eq!(f.mutations(), vec![]);
}

#[test]
fn every_entry_detail_is_read_for_backups() {
    let f = Fixture::new(Quirk::None);
    let e = f
        .client
        .entry(&token(), ME, MANGA, RemoteId(2))
        .unwrap()
        .unwrap();
    assert_eq!(
        e.details,
        crate::EntryDetails {
            notes: Some("fictional note 2".into()),
            started: Some(crate::PartialDate {
                year: Some(2031),
                month: Some(4),
                day: None,
            }),
            completed: None,
            repeat: 1,
            priority: 0,
            private: false,
            advanced_scores: Some(json!({ "Story": 0.0 })),
        }
    );
    assert!(!e.details.has_advanced_scores());
}

#[test]
fn an_entry_with_section_scores_is_not_removed() {
    let f = Fixture::new(Quirk::None);
    f.site.lock().unwrap().works[1].advanced = true;
    let refused = Err(Error::Unsupported(
        "removing an entry with section scores: a backup cannot restore them yet",
    ));
    assert_eq!(
        f.client.remove_entry(&token(), ME, MANGA, RemoteId(2)),
        refused
    );
    let op = ListOp::RemoveEntry {
        kind: MANGA,
        media: RemoteId(2),
    };
    assert_eq!(
        f.client.dry_run(&token(), ME, &op),
        refused.map(|_: bool| vec![])
    );
    assert_eq!(f.mutations(), vec![]);
    // Without them it goes.
    assert_eq!(
        f.client.remove_entry(&token(), ME, MANGA, RemoteId(1)),
        Ok(true)
    );
}

/// The owner's manual check of list writes on their own account. Never
/// run by CI or by the weekly schema check. Run it only after a backup,
/// on an account you own, with:
///
/// ```sh
/// TRACKER_LIVE_WRITES=1 TRACKER_LIVE_WRITES_CONFIRM="<your account name>" \
///   cargo test -p tracker -- --ignored owner_list_write_check --nocapture
/// ```
///
/// The confirmation is an environment variable because the test harness
/// takes no arguments of its own; it must equal the name of the account
/// the stored login belongs to. It makes a uniquely named temporary list,
/// renames it and deletes it, with every check of a normal write, after a
/// fresh backup. On a failure it stops and says what may be left.
#[test]
#[ignore = "writes to the owner's real account; see the doc comment"]
fn owner_list_write_check() {
    if std::env::var("TRACKER_LIVE_WRITES").as_deref() != Ok("1") {
        eprintln!("TRACKER_LIVE_WRITES is not 1: nothing done");
        return;
    }
    let Ok(confirm) = std::env::var("TRACKER_LIVE_WRITES_CONFIRM") else {
        panic!("set TRACKER_LIVE_WRITES_CONFIRM to your account name");
    };
    let mut store = crate::secret::SessionStore::open(ID);
    let token = store
        .load()
        .expect("secret store")
        .expect("no stored login: log in with the app first");
    let client = Client::new(ClientIds::from_env());
    let me = client.viewer(&token).expect("viewer");
    assert_eq!(
        me.name, confirm,
        "the stored login is not the confirmed account: nothing done"
    );
    let dir = crate::backup::default_dir().expect("no data folder");
    let editor = crate::editor::ListEditor::new(&client, &token, me.id, &dir);
    let backup = editor.ensure_backup().expect("backup");
    eprintln!("backup: {backup:?}");
    let settings_before = client.list_settings(&token).expect("settings");

    let mut r = [0u8; 4];
    getrandom::fill(&mut r).unwrap();
    let name = format!("nimbus-check-{:08x}", u32::from_le_bytes(r));
    let renamed = format!("{name}-renamed");
    let kind = MediaKind::Manga;
    let ops = [
        ListOp::CreateList {
            kind,
            name: name.clone(),
        },
        ListOp::RenameList {
            kind,
            from: name.clone(),
            to: renamed.clone(),
            resume: false,
        },
        ListOp::DeleteList {
            kind,
            name: renamed.clone(),
        },
    ];
    for op in &ops {
        let planned = editor.dry_run(op).expect("dry run");
        eprintln!(
            "{op:?} will send:\n{}",
            serde_json::to_string_pretty(&planned).unwrap()
        );
        if let Err(e) = editor.apply(op) {
            panic!(
                "{op:?} failed: {e}\nCheck the lists {name:?} and {renamed:?} on the site; \
                 the backup above has the state before."
            );
        }
    }
    let names = client.custom_lists(&token, kind).expect("names");
    assert!(
        !names.iter().any(|n| *n == name || *n == renamed),
        "a temporary list is left: {names:?}"
    );
    assert_eq!(
        client.list_settings(&token).expect("settings"),
        settings_before,
        "the settings differ after the full cycle"
    );
    eprintln!("every check passed; the temporary list is gone");
}
