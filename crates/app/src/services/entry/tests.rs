// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use domain::entry::{EditId, ScoreFormat};
use tracker::{ListStatus, fake};

use super::*;

fn snapshot() -> RemoteSnapshot {
    RemoteSnapshot {
        entries: vec![
            fake::entry(MediaKind::Anime, 1, "Kite Season", ListStatus::Current, 3),
            fake::entry(MediaKind::Anime, 2, "Paper Moon", ListStatus::Planning, 0),
        ],
        owner: Some(UserId(7)),
        ..RemoteSnapshot::default()
    }
}

fn key(id: u64) -> WorkKey {
    WorkKey {
        kind: MediaKind::Anime,
        id: tracker::RemoteId(id),
    }
}

fn queued(id: i64, work: u64, field: EntryField, value: FieldValue) -> QueuedEdit {
    QueuedEdit {
        id: EditId::from_raw(id),
        key: entry_key(key(work)),
        field,
        value,
        base: FieldValue::Flag(false),
        not_before: None,
        cause: None,
        enqueued_at: Timestamp::EPOCH,
        attempts: 0,
        last_error: None,
    }
}

#[test]
fn queued_and_unanswered_edits_lay_over_the_lists() {
    let state = EntryState {
        edits: Arc::new(EntryEdits {
            owner: Some(UserId(7)),
            score_format: Some(ScoreFormat::Point10Decimal),
            edits: vec![
                queued(1, 1, EntryField::Progress, FieldValue::Count(5)),
                queued(
                    2,
                    1,
                    EntryField::Score,
                    FieldValue::Score(FormatScore::new(ScoreFormat::Point10Decimal, 85)),
                ),
            ],
            ..EntryEdits::default()
        }),
        unanswered: vec![(
            3,
            key(1),
            Unanswered::Set(EntryField::Progress, FieldValue::Count(6)),
        )],
        ..EntryState::default()
    };
    let shown = overlay(&snapshot(), &state);
    let e = &shown.entries[0];
    assert_eq!(e.progress.count, 6, "the unanswered edit is the latest");
    assert_eq!(e.format_score, Some(85));
    assert_eq!(e.score.map(tracker::Score::points), Some(85));
    assert_eq!(
        shown.entries[1],
        snapshot().entries[1],
        "other works untouched"
    );
}

#[test]
fn a_queued_removal_hides_the_entry_until_undone() {
    let mut state = EntryState {
        edits: Arc::new(EntryEdits {
            edits: vec![queued(1, 2, EntryField::Delete, FieldValue::Flag(true))],
            ..EntryEdits::default()
        }),
        ..EntryState::default()
    };
    assert_eq!(overlay(&snapshot(), &state).entries.len(), 1);
    state.unanswered.push((9, key(2), Unanswered::Undo));
    assert_eq!(overlay(&snapshot(), &state).entries.len(), 2);
}

#[test]
fn entries_and_values_convert_both_ways() {
    let mut e = fake::entry(MediaKind::Manga, 5, "Ink", ListStatus::Current, 3);
    e.progress.volumes = 1;
    e.custom_lists = vec!["———☆☆———".into()];
    e.details.notes = Some("n".into());
    let v = values_of(&e, Some(ScoreFormat::Point5));
    assert_eq!(v.lists.len(), 1);
    let mut back = e.clone();
    write_values(&mut back, &v);
    assert_eq!(back, e);
    // A score the tracker sent in the owner's format is taken as is.
    e.score = tracker::Score::new(85);
    e.format_score = Some(40);
    assert_eq!(
        entry_score(&e, Some(ScoreFormat::Point5)),
        FormatScore::new(ScoreFormat::Point5, 40)
    );
    // Without it, the 100-point copy is converted.
    e.format_score = None;
    assert_eq!(
        entry_score(&e, Some(ScoreFormat::Point5)),
        FormatScore::new(ScoreFormat::Point5, 40)
    );
}

#[test]
fn without_a_sync_worker_nothing_can_be_edited() {
    let s = Services::detached();
    assert_eq!(s.can_edit(key(1)), Err(EditBlocked::Unavailable));
    assert_eq!(s.can_favourite(key(1)), Err(EditBlocked::Unavailable));
    assert_eq!(s.entry_view(key(1)), None);
}
