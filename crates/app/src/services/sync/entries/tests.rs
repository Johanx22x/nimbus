// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Entry edits through the engine, against the fake tracker: what is
//! sent, when, and what is asked instead.

use std::time::{Duration, SystemTime};

use domain::{
    conflict::Keep,
    entry::{EntryChange, EntryField, FieldValue, FormatScore, ScoreFormat},
    time::Timestamp,
};
use tracker::{
    EntryWrite, Error, ListStatus, MediaKind, RemoteId, UserId,
    fake::{self, FakeWrite},
    sync::WorkKey,
};

use super::super::{
    Engine,
    tests::{Fixture, OWNER, engine, fixture},
};
use crate::services::entry::{EntryCommand, EntryRequest, Refused};

/// Kite Season: an anime on the tracker, no local copy, so the progress
/// planner leaves it alone.
const KITE: WorkKey = WorkKey {
    kind: MediaKind::Anime,
    id: RemoteId(12),
};

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

fn ask(e: &mut Engine, key: WorkKey, request: EntryRequest) -> Result<(), Refused> {
    e.queue_entry(
        &EntryCommand {
            seq: 1,
            owner: OWNER,
            key,
            request,
        },
        at(0),
    )
    .map_err(|r| r.why)
}

fn edit(e: &mut Engine, changes: Vec<EntryChange>) {
    ask(e, KITE, EntryRequest::Edit(changes)).unwrap();
}

/// A signed-in engine after its first pass.
fn ready(f: &Fixture) -> Engine {
    f.fake.set_score_format(Some(ScoreFormat::Point10Decimal));
    let mut e = engine(f, true);
    e.cycle(at(0));
    e
}

fn saves(f: &Fixture) -> Vec<EntryWrite> {
    f.fake
        .writes()
        .into_iter()
        .filter_map(|w| match w {
            FakeWrite::SaveEntry(w) => Some(w),
            _ => None,
        })
        .collect()
}

fn kite(f: &Fixture) -> tracker::ListEntry {
    f.fake.listed(MediaKind::Anime, RemoteId(12)).unwrap()
}

fn score(tenths: u16) -> Option<FormatScore> {
    FormatScore::new(ScoreFormat::Point10Decimal, tenths)
}

#[test]
fn only_the_fields_edited_are_sent_in_the_accounts_format() {
    let f = fixture();
    let mut e = ready(&f);
    edit(
        &mut e,
        vec![
            EntryChange::Score(score(85)),
            EntryChange::Notes("second watch".into()),
        ],
    );
    let report = e.cycle(at(1));
    assert_eq!(report.refused_edits, Vec::new());
    let mut want = EntryWrite::new(MediaKind::Anime, RemoteId(12));
    want.entry = kite(&f).entry_id;
    want.account_format = Some(ScoreFormat::Point10Decimal);
    want.score = Some(score(85));
    want.notes = Some("second watch".into());
    assert_eq!(saves(&f), [want]);
    assert_eq!(kite(&f).format_score, Some(85));
    assert!(e.entry_edits(0).edits.is_empty(), "sent and settled");
    // Nothing more goes on the next pass.
    e.cycle(at(2));
    assert_eq!(saves(&f).len(), 1);
}

#[test]
fn edits_merge_per_field_and_one_back_to_the_start_is_dropped() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Progress(4)]);
    edit(
        &mut e,
        vec![EntryChange::Progress(5), EntryChange::Repeat(1)],
    );
    edit(&mut e, vec![EntryChange::Repeat(0)]);
    assert_eq!(e.entry_edits(0).edits.len(), 1, "progress only, once");
    e.cycle(at(1));
    let s = saves(&f);
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].progress, s[0].repeat), (Some(5), None));
}

#[test]
fn edits_made_offline_wait_and_go_once_the_tracker_answers() {
    let f = fixture();
    let mut e = ready(&f);
    f.fake.set_offline(true);
    edit(&mut e, vec![EntryChange::Private(true)]);
    let report = e.cycle(at(1));
    assert!(report.retry_in.is_some());
    assert_eq!(saves(&f), Vec::new());
    assert_eq!(e.entry_edits(0).edits.len(), 1, "still queued");
    f.fake.set_offline(false);
    e.cycle(at(2));
    assert_eq!(saves(&f).len(), 1);
    assert!(kite(&f).details.private);
}

#[test]
fn a_failure_that_may_pass_is_retried_then_given_up() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Repeat(2)]);
    // An answer that cannot be read: the save may or may not have been
    // made, so it is tried again, up to the tries every change gets.
    for i in 0..super::super::MAX_ATTEMPTS {
        f.fake
            .refuse_updates(RemoteId(12), Error::Decode("unreadable".into()));
        let report = e.cycle(at(u64::from(i) + 1));
        if i + 1 < super::super::MAX_ATTEMPTS {
            assert!(report.refused_edits.is_empty(), "try {i}");
            assert!(report.retry_in.is_some());
        } else {
            assert_eq!(report.refused_edits.len(), 1, "given up");
        }
    }
    assert_eq!(e.entry_edits(0).edits, Vec::new());
}

#[test]
fn a_refused_edit_rolls_back_with_a_reason() {
    let f = fixture();
    let mut e = ready(&f);
    f.fake
        .refuse_updates(RemoteId(12), Error::Invalid("not accepted"));
    edit(&mut e, vec![EntryChange::Notes("x".into())]);
    let report = e.cycle(at(1));
    assert_eq!(report.refused_edits.len(), 1);
    let r = &report.refused_edits[0];
    assert_eq!(
        (r.key, r.fields.as_slice()),
        (KITE, &[EntryField::Notes][..])
    );
    assert!(matches!(r.why, Refused::Tracker(_)));
    assert!(e.entry_edits(0).edits.is_empty(), "nothing left to show");
}

#[test]
fn another_accounts_request_is_refused() {
    let f = fixture();
    let mut e = ready(&f);
    let other = e.queue_entry(
        &EntryCommand {
            seq: 2,
            owner: UserId(8),
            key: KITE,
            request: EntryRequest::Edit(vec![EntryChange::Repeat(3)]),
        },
        at(0),
    );
    assert_eq!(other.unwrap_err().why, Refused::SignedOut);
    // Signed out: nothing is queued either.
    let f = fixture();
    let mut e = engine(&f, false);
    e.cycle(at(0));
    assert_eq!(
        ask(
            &mut e,
            KITE,
            EntryRequest::Edit(vec![EntryChange::Repeat(3)])
        ),
        Err(Refused::SignedOut)
    );
    assert!(e.entry_edits(0).owner.is_none());
}

#[test]
fn a_field_changed_only_on_the_tracker_is_kept_and_ours_still_goes() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Notes("mine".into())]);
    // Meanwhile, on the site: the progress moves on.
    let mut there = kite(&f);
    there.progress.count = 9;
    f.fake.put_entry(there);
    e.cycle(at(1));
    let s = saves(&f);
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].notes.as_deref(), s[0].progress), (Some("mine"), None));
    assert_eq!(kite(&f).progress.count, 9);
    assert_eq!(e.entry_edits(0).conflicts, Vec::new());
}

fn notes_on_the_site(f: &Fixture, text: &str) {
    let mut there = kite(f);
    there.details.notes = Some(text.into());
    f.fake.put_entry(there);
}

#[test]
fn both_sides_changing_a_field_asks_and_keeping_this_device_sends_it() {
    let f = fixture();
    let mut e = ready(&f);
    edit(
        &mut e,
        vec![EntryChange::Notes("mine".into()), EntryChange::Repeat(1)],
    );
    notes_on_the_site(&f, "theirs");
    e.cycle(at(1));
    let held = e.entry_edits(0).conflicts.clone();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].field, EntryField::Notes);
    assert_eq!(held[0].tracker, FieldValue::Text("theirs".into()));
    assert_eq!(held[0].device, FieldValue::Text("mine".into()));
    // The other field did not wait for the question.
    assert_eq!(saves(&f).len(), 1);
    assert_eq!(saves(&f)[0].notes, None);
    // Asked again on the next pass? No: it waits for the user.
    e.cycle(at(2));
    assert_eq!(saves(&f).len(), 1);

    assert!(
        e.resolve_entry_conflict(&held[0], Keep::Device, at(3))
            .unwrap()
    );
    e.cycle(at(4));
    assert_eq!(saves(&f).len(), 2);
    assert_eq!(kite(&f).details.notes.as_deref(), Some("mine"));
    assert_eq!(e.entry_edits(0).conflicts, Vec::new());
}

#[test]
fn keeping_the_tracker_drops_the_edit() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Notes("mine".into())]);
    notes_on_the_site(&f, "theirs");
    e.cycle(at(1));
    let held = e.entry_edits(0).conflicts[0].clone();
    assert!(
        !e.resolve_entry_conflict(&held, Keep::Tracker, at(2))
            .unwrap()
    );
    e.cycle(at(3));
    assert_eq!(saves(&f), Vec::new());
    assert_eq!(kite(&f).details.notes.as_deref(), Some("theirs"));
    let edits = e.entry_edits(0);
    assert_eq!(edits.edits, Vec::new());
    assert_eq!(edits.conflicts, Vec::new());
}

#[test]
fn the_same_change_on_both_sides_is_settled_without_asking() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Notes("same".into())]);
    notes_on_the_site(&f, "same");
    e.cycle(at(1));
    assert_eq!(saves(&f), Vec::new());
    assert_eq!(e.entry_edits(0).conflicts, Vec::new());
}

/// Thirty lists with long, decorative names.
fn many_lists(f: &Fixture) -> Vec<String> {
    let names: Vec<String> = (0..30)
        .map(|i| format!("{i:02} ———☆☆——— a rather long list name, kept as it is"))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    f.fake.set_custom_lists(MediaKind::Anime, &refs);
    names
}

#[test]
fn list_ticks_on_different_lists_merge_in_the_trackers_order() {
    let f = fixture();
    let names = many_lists(&f);
    let mut there = kite(&f);
    there.custom_lists = vec![names[3].clone()];
    f.fake.put_entry(there);
    let mut e = ready(&f);
    edit(
        &mut e,
        vec![
            EntryChange::List {
                name: names[29].clone(),
                member: true,
            },
            EntryChange::List {
                name: names[3].clone(),
                member: false,
            },
            EntryChange::List {
                name: names[0].clone(),
                member: true,
            },
        ],
    );
    // On the site, meanwhile: another list ticked.
    let mut there = kite(&f);
    there.custom_lists.push(names[10].clone());
    f.fake.put_entry(there);
    e.cycle(at(1));
    let s = saves(&f);
    assert_eq!(s.len(), 1);
    assert_eq!(
        s[0].custom_lists.as_deref(),
        Some(&[names[0].clone(), names[10].clone(), names[29].clone()][..])
    );
    assert_eq!(e.entry_edits(0).conflicts, Vec::new());
}

#[test]
fn a_list_deleted_on_the_tracker_is_taken_back() {
    let f = fixture();
    let names = many_lists(&f);
    let mut e = ready(&f);
    edit(
        &mut e,
        vec![EntryChange::List {
            name: names[5].clone(),
            member: true,
        }],
    );
    let rest: Vec<&str> = names
        .iter()
        .filter(|n| **n != names[5])
        .map(String::as_str)
        .collect();
    f.fake.set_custom_lists(MediaKind::Anime, &rest);
    let report = e.cycle(at(1));
    assert_eq!(report.refused_edits.len(), 1);
    assert_eq!(report.refused_edits[0].why, Refused::ListGone);
    assert_eq!(saves(&f), Vec::new());
}

fn removals(f: &Fixture) -> usize {
    f.fake
        .writes()
        .iter()
        .filter(|w| matches!(w, FakeWrite::RemoveEntry { .. }))
        .count()
}

fn delete(e: &mut Engine, until: u64) -> Result<(), Refused> {
    ask(
        e,
        KITE,
        EntryRequest::Delete {
            not_before: Timestamp::from_system_time(at(until)),
        },
    )
}

#[test]
fn a_removal_waits_for_its_undo_window_and_can_be_taken_back() {
    let f = fixture();
    let mut e = ready(&f);
    delete(&mut e, 10).unwrap();
    assert_eq!(
        ask(
            &mut e,
            KITE,
            EntryRequest::Edit(vec![EntryChange::Repeat(1)])
        ),
        Err(Refused::SignedOut),
        "no edits while it goes"
    );
    let report = e.cycle(at(1));
    assert_eq!(removals(&f), 0, "inside the window");
    assert!(
        report
            .entries_due_in
            .is_some_and(|d| d <= Duration::from_secs(10))
    );
    ask(&mut e, KITE, EntryRequest::UndoDelete).unwrap();
    e.cycle(at(11));
    assert_eq!(removals(&f), 0, "undone");
    assert!(f.fake.listed(MediaKind::Anime, RemoteId(12)).is_some());
}

#[test]
fn a_removal_goes_after_its_window_and_an_undo_then_is_too_late() {
    let f = fixture();
    let mut e = ready(&f);
    edit(&mut e, vec![EntryChange::Notes("dropped with it".into())]);
    delete(&mut e, 10).unwrap();
    e.cycle(at(11));
    assert_eq!(removals(&f), 1);
    assert!(f.fake.listed(MediaKind::Anime, RemoteId(12)).is_none());
    assert!(saves(&f).is_empty(), "the entry's other edits went with it");
    assert_eq!(e.entry_edits(0).edits, Vec::new());
    assert_eq!(
        ask(&mut e, KITE, EntryRequest::UndoDelete),
        Err(Refused::TooLate)
    );
}

#[test]
fn a_removal_of_an_entry_changed_on_the_tracker_asks() {
    let f = fixture();
    let mut e = ready(&f);
    delete(&mut e, 10).unwrap();
    notes_on_the_site(&f, "changed there");
    e.cycle(at(11));
    assert_eq!(removals(&f), 0);
    let held = e.entry_edits(0).conflicts.clone();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].field, EntryField::Delete);
    assert_eq!(
        held[0].tracker_entry.as_ref().map(|v| v.notes.as_str()),
        Some("changed there")
    );
    // Removing it anyway.
    assert!(
        e.resolve_entry_conflict(&held[0], Keep::Device, at(12))
            .unwrap()
    );
    e.cycle(at(13));
    assert_eq!(removals(&f), 1);
}

fn toggles(f: &Fixture) -> usize {
    f.fake
        .writes()
        .iter()
        .filter(|w| matches!(w, FakeWrite::ToggleFavourite { .. }))
        .count()
}

#[test]
fn a_favourite_is_set_not_flipped() {
    let f = fixture();
    f.fake.put_favourite(MediaKind::Anime, RemoteId(12), true);
    let mut e = ready(&f);
    // Already a favourite on the site: asking for it changes nothing.
    ask(&mut e, KITE, EntryRequest::Favourite(true)).unwrap();
    e.cycle(at(1));
    assert_eq!(toggles(&f), 0);
    assert!(f.fake.is_favourite(MediaKind::Anime, RemoteId(12)));
    assert_eq!(e.entry_edits(0).favourites.get(&KITE), Some(&true));
    // Off, then on and off again before a pass: one change, once.
    ask(&mut e, KITE, EntryRequest::Favourite(false)).unwrap();
    e.cycle(at(2));
    ask(&mut e, KITE, EntryRequest::Favourite(true)).unwrap();
    ask(&mut e, KITE, EntryRequest::Favourite(false)).unwrap();
    e.cycle(at(3));
    e.cycle(at(4));
    assert_eq!(toggles(&f), 1);
    assert!(!f.fake.is_favourite(MediaKind::Anime, RemoteId(12)));
}

#[test]
fn a_favourite_needs_no_entry() {
    let f = fixture();
    let mut e = ready(&f);
    let unlisted = WorkKey {
        kind: MediaKind::Manga,
        id: RemoteId(77),
    };
    ask(&mut e, unlisted, EntryRequest::Favourite(true)).unwrap();
    e.cycle(at(1));
    assert!(f.fake.is_favourite(MediaKind::Manga, RemoteId(77)));
    assert!(f.fake.listed(MediaKind::Manga, RemoteId(77)).is_none());
}

#[test]
fn a_work_finished_on_the_device_while_planned_gives_way_to_the_tracker() {
    // Planning on both; this device starts it (Current), the site moved
    // it to Paused meanwhile: the side effect is not worth a question.
    let f = fixture();
    f.fake.put_entry(fake::entry(
        MediaKind::Anime,
        12,
        "Kite Season",
        ListStatus::Planning,
        0,
    ));
    let mut e = ready(&f);
    edit(
        &mut e,
        vec![
            EntryChange::Status(domain::tracker::ListStatus::Current),
            EntryChange::Progress(1),
        ],
    );
    let mut there = kite(&f);
    there.status = ListStatus::Paused;
    f.fake.put_entry(there);
    e.cycle(at(1));
    let s = saves(&f);
    assert_eq!((s[0].status, s[0].progress), (None, Some(1)));
    assert_eq!(e.entry_edits(0).conflicts, Vec::new());
}
