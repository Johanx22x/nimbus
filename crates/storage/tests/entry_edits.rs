// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The entry outbox: per-field merging, acknowledgement after a newer
//! edit, the removal row, and one account's rows only.

mod common;

use common::{Fixture, at};
use domain::entry::{EntryConflict, EntryField, EntryKey, FieldValue};
use domain::library::MediaKind;
use domain::tracker::{AccountId, RemoteId, TrackerKey};
use storage::{EditQueued, Error, NewEdit};

fn tracker() -> TrackerKey {
    TrackerKey::new("fake").unwrap()
}

fn account(id: &str) -> AccountId {
    AccountId::new(id).unwrap()
}

fn key(id: &str) -> EntryKey {
    EntryKey {
        kind: MediaKind::Anime,
        id: RemoteId::new(id).unwrap(),
    }
}

fn edit(work: &str, field: EntryField, value: FieldValue, base: FieldValue) -> NewEdit {
    NewEdit {
        key: key(work),
        field,
        value,
        base,
        not_before: None,
        cause: None,
    }
}

fn claimed(owner: &str) -> Fixture {
    let f = Fixture::new();
    f.store
        .claim_tracker(&tracker(), &account(owner), at(1))
        .unwrap();
    f
}

#[test]
fn a_newer_edit_of_a_field_replaces_it_and_keeps_the_first_base() {
    let f = claimed("1");
    let s = &f.store;
    let q = |v: u32| {
        s.entry_edit_queue(
            &tracker(),
            &account("1"),
            vec![edit(
                "5",
                EntryField::Progress,
                FieldValue::Count(v),
                FieldValue::Count(v - 1),
            )],
            at(2),
        )
        .unwrap()[0]
    };
    let EditQueued::Queued(first) = q(3) else {
        panic!("queued")
    };
    let EditQueued::Queued(second) = q(4) else {
        panic!("queued")
    };
    assert_ne!(first, second, "a new row, at the back");
    let rows = s.entry_edits(&tracker()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, FieldValue::Count(4));
    assert_eq!(rows[0].base, FieldValue::Count(2), "the base of the first");
    // Acknowledging the replaced row leaves the newer one.
    assert!(!s.entry_edit_ack(first).unwrap());
    assert_eq!(s.entry_edits(&tracker()).unwrap().len(), 1);
    // Back to the base: nothing is left to send.
    let back = s
        .entry_edit_queue(
            &tracker(),
            &account("1"),
            vec![edit(
                "5",
                EntryField::Progress,
                FieldValue::Count(2),
                FieldValue::Count(4),
            )],
            at(3),
        )
        .unwrap();
    assert_eq!(back, [EditQueued::Undone]);
    assert_eq!(s.entry_edits(&tracker()).unwrap(), Vec::new());
}

#[test]
fn fields_and_works_are_kept_apart_and_lists_by_name() {
    let f = claimed("1");
    let s = &f.store;
    let long = "———☆☆——— a long and decorative name".to_owned();
    s.entry_edit_queue(
        &tracker(),
        &account("1"),
        vec![
            edit(
                "5",
                EntryField::Notes,
                FieldValue::Text("a".into()),
                FieldValue::Text(String::new()),
            ),
            edit(
                "6",
                EntryField::Notes,
                FieldValue::Text("b".into()),
                FieldValue::Text(String::new()),
            ),
            edit(
                "5",
                EntryField::List(long.clone()),
                FieldValue::Flag(true),
                FieldValue::Flag(false),
            ),
            edit(
                "5",
                EntryField::List("Other".into()),
                FieldValue::Flag(true),
                FieldValue::Flag(false),
            ),
        ],
        at(2),
    )
    .unwrap();
    let rows = s.entry_edits(&tracker()).unwrap();
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .any(|r| r.field == EntryField::List(long.clone()))
    );
    // Dropping the entry keeps the favourite and drops the rest.
    s.entry_edit_queue(
        &tracker(),
        &account("1"),
        vec![edit(
            "5",
            EntryField::Favourite,
            FieldValue::Flag(true),
            FieldValue::Flag(false),
        )],
        at(3),
    )
    .unwrap();
    assert_eq!(
        s.entry_edits_drop_entry(&tracker(), &account("1"), &key("5"))
            .unwrap(),
        3
    );
    let left: Vec<_> = s
        .entry_edits(&tracker())
        .unwrap()
        .into_iter()
        .map(|r| (r.key.id, r.field))
        .collect();
    assert_eq!(
        left,
        [
            (RemoteId::new("6").unwrap(), EntryField::Notes),
            (RemoteId::new("5").unwrap(), EntryField::Favourite)
        ]
    );
}

#[test]
fn another_accounts_edits_are_held_and_never_shown() {
    let f = claimed("1");
    let s = &f.store;
    s.entry_edit_queue(
        &tracker(),
        &account("1"),
        vec![edit(
            "5",
            EntryField::Repeat,
            FieldValue::Count(1),
            FieldValue::Count(0),
        )],
        at(2),
    )
    .unwrap();
    // Queuing for an account that does not own the state is refused.
    let err = s
        .entry_edit_queue(
            &tracker(),
            &account("2"),
            vec![edit(
                "5",
                EntryField::Repeat,
                FieldValue::Count(2),
                FieldValue::Count(0),
            )],
            at(2),
        )
        .unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    // Another account signs in: the first one's rows wait, unseen.
    s.claim_tracker(&tracker(), &account("2"), at(3)).unwrap();
    assert_eq!(s.entry_edits(&tracker()).unwrap(), Vec::new());
    assert_eq!(s.entry_edits_held(&tracker()).unwrap(), 1);
    // And come back with it.
    s.claim_tracker(&tracker(), &account("1"), at(4)).unwrap();
    assert_eq!(s.entry_edits(&tracker()).unwrap().len(), 1);
}

#[test]
fn a_removal_keeps_its_undo_window_and_questions_belong_to_the_owner() {
    let f = claimed("1");
    let s = &f.store;
    s.entry_edit_queue(
        &tracker(),
        &account("1"),
        vec![NewEdit {
            not_before: Some(at(10)),
            ..edit(
                "5",
                EntryField::Delete,
                FieldValue::Flag(true),
                FieldValue::Fingerprint(42),
            )
        }],
        at(2),
    )
    .unwrap();
    let rows = s.entry_edits(&tracker()).unwrap();
    assert_eq!(rows[0].not_before, Some(at(10)));
    let c = EntryConflict {
        key: key("5"),
        field: EntryField::Delete,
        base: FieldValue::Fingerprint(42),
        device: FieldValue::Flag(true),
        device_at: at(2),
        tracker: FieldValue::Fingerprint(43),
        tracker_entry: Some(domain::entry::EntryValues::default()),
        tracker_at: None,
    };
    s.set_entry_conflicts(&tracker(), &account("1"), vec![c.clone()])
        .unwrap();
    assert_eq!(s.entry_conflicts(&tracker()).unwrap(), [c]);
    s.claim_tracker(&tracker(), &account("2"), at(3)).unwrap();
    assert_eq!(s.entry_conflicts(&tracker()).unwrap(), Vec::new());
    // Another account's undo never reaches the first one's row.
    assert!(
        !s.entry_edit_drop(&tracker(), &account("2"), &key("5"), &EntryField::Delete)
            .unwrap()
    );
    s.claim_tracker(&tracker(), &account("1"), at(4)).unwrap();
    assert_eq!(s.entry_edits(&tracker()).unwrap().len(), 1);
}

#[test]
fn side_effects_go_with_the_edit_that_caused_them() {
    let f = claimed("1");
    let s = &f.store;
    let status = |v: &str| FieldValue::Text(v.into());
    let queue = |edits: Vec<NewEdit>| {
        s.entry_edit_queue(&tracker(), &account("1"), edits, at(2))
            .unwrap()
    };
    queue(vec![
        edit(
            "5",
            EntryField::Status,
            status("completed"),
            status("current"),
        ),
        NewEdit {
            cause: Some(EntryField::Status),
            ..edit("5", EntryField::Completed, status("today"), status(""))
        },
    ]);
    let rows = s.entry_edits(&tracker()).unwrap();
    assert_eq!(rows[1].cause, Some(EntryField::Status));
    // The user changes the status again: the old one's date goes.
    queue(vec![edit(
        "5",
        EntryField::Status,
        status("paused"),
        status("current"),
    )]);
    let fields: Vec<_> = s
        .entry_edits(&tracker())
        .unwrap()
        .into_iter()
        .map(|r| r.field)
        .collect();
    assert_eq!(fields, [EntryField::Status]);
    // And dropping a cause drops what it brought.
    queue(vec![NewEdit {
        cause: Some(EntryField::Status),
        ..edit("5", EntryField::Started, status("today"), status(""))
    }]);
    assert_eq!(
        s.entry_edits_drop_caused(&tracker(), &account("1"), &key("5"), &EntryField::Status)
            .unwrap(),
        1
    );
}

#[test]
fn removals_not_armed_are_cancelled_and_armed_ones_stay() {
    let f = claimed("1");
    let s = &f.store;
    let removal = |work: &str, until: i64| NewEdit {
        not_before: Some(at(until)),
        ..edit(
            work,
            EntryField::Delete,
            FieldValue::Flag(true),
            FieldValue::Fingerprint(1),
        )
    };
    s.entry_edit_queue(
        &tracker(),
        &account("1"),
        vec![removal("5", 10), removal("6", 100)],
        at(2),
    )
    .unwrap();
    assert_eq!(s.entry_removals_arm(&tracker(), at(50)).unwrap(), 1);
    let rows = s.entry_edits(&tracker()).unwrap();
    assert_eq!(rows[0].not_before, None, "armed");
    assert_eq!(s.entry_removals_cancel_unarmed(&tracker()).unwrap(), 1);
    let left: Vec<_> = s
        .entry_edits(&tracker())
        .unwrap()
        .into_iter()
        .map(|r| r.key)
        .collect();
    assert_eq!(left, [key("5")]);
}
