// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sync outbox: order, replacement, acknowledgement and links.

mod common;

use std::path::Path;

use common::{Fixture, at, sample};
use domain::ids::{OutboxId, WorkId};
use domain::outbox::{OutboxTarget, ProgressUpdate};
use domain::tracker::{
    AccountId, Claim, ListStatus, RemoteId, Score, TrackerKey, TrackerLink, TrackerOwner,
};
use storage::{Error, Queue};

fn queue(tracker: &TrackerKey, update: ProgressUpdate) -> Queue {
    Queue {
        tracker: tracker.clone(),
        owner: None,
        update,
        target: None,
    }
}

fn update(chapters: u32) -> ProgressUpdate {
    ProgressUpdate {
        chapters,
        volumes: None,
        status: None,
    }
}

fn setup() -> (Fixture, WorkId, WorkId, TrackerKey) {
    let f = Fixture::new();
    f.store
        .upsert_library(sample(Path::new("/lib")), at(1))
        .unwrap();
    let works = f.store.works(None).unwrap();
    (
        f,
        works[0].id,
        works[1].id,
        TrackerKey::new("example").unwrap(),
    )
}

#[test]
fn entries_come_out_in_the_order_they_went_in() {
    let (f, a, b, tracker) = setup();
    let first = f
        .store
        .outbox_enqueue(a, &tracker, update(1), at(10))
        .unwrap()
        .id;
    let second = f
        .store
        .outbox_enqueue(b, &tracker, update(4), at(11))
        .unwrap()
        .id;
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    let order: Vec<_> = pending
        .iter()
        .map(|e| (e.id, e.work().unwrap(), e.update.chapters))
        .collect();
    assert_eq!(order, [(first, a, 1), (second, b, 4)]);
    assert_eq!(pending[0].enqueued_at, at(10));
    assert_eq!(f.store.outbox_dequeue(&tracker, 1).unwrap().len(), 1);

    // Dequeue does not remove; ack does, and only once.
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 2);
    assert!(f.store.outbox_ack(first).unwrap());
    assert!(!f.store.outbox_ack(first).unwrap());
    let left: Vec<_> = f
        .store
        .outbox_dequeue(&tracker, 10)
        .unwrap()
        .iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(left, [second]);
}

#[test]
fn a_newer_update_replaces_the_pending_one_and_moves_to_the_back() {
    let (f, a, b, tracker) = setup();
    let stale = f
        .store
        .outbox_enqueue(a, &tracker, update(1), at(10))
        .unwrap()
        .id;
    f.store
        .outbox_enqueue(b, &tracker, update(4), at(11))
        .unwrap();
    let sent = f.store.outbox_dequeue(&tracker, 1).unwrap();
    assert_eq!(sent[0].id, stale);

    // While the first is in flight, more reading happens.
    let fresh = f
        .store
        .outbox_enqueue(
            a,
            &tracker,
            ProgressUpdate {
                chapters: 2,
                volumes: Some(1),
                status: Some(ListStatus::Current),
            },
            at(12),
        )
        .unwrap()
        .id;
    assert!(fresh > stale);
    // The ack of the stale send must not drop the fresh update.
    assert!(!f.store.outbox_ack(stale).unwrap());
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    let order: Vec<_> = pending
        .iter()
        .map(|e| (e.work().unwrap(), e.update.chapters))
        .collect();
    assert_eq!(order, [(b, 4), (a, 2)]);
    assert_eq!(pending[1].update.volumes, Some(1));
    assert_eq!(pending[1].update.status, Some(ListStatus::Current));
}

#[test]
fn ids_are_never_reused() {
    let (f, a, b, tracker) = setup();
    let first = f
        .store
        .outbox_enqueue(a, &tracker, update(1), at(10))
        .unwrap()
        .id;
    assert!(f.store.outbox_ack(first).unwrap());
    // The table is empty again; a reused id would let a late ack of
    // `first` remove this entry.
    let next = f
        .store
        .outbox_enqueue(b, &tracker, update(1), at(11))
        .unwrap()
        .id;
    assert!(next > first);
    assert!(!f.store.outbox_ack(first).unwrap());
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 1);
}

#[test]
fn trackers_have_separate_queues() {
    let (f, a, _, tracker) = setup();
    let other = TrackerKey::new("other").unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(1), at(10))
        .unwrap();
    f.store
        .outbox_enqueue(a, &other, update(2), at(11))
        .unwrap();
    assert_eq!(
        f.store.outbox_dequeue(&tracker, 10).unwrap()[0]
            .update
            .chapters,
        1
    );
    assert_eq!(
        f.store.outbox_dequeue(&other, 10).unwrap()[0]
            .update
            .chapters,
        2
    );
}

#[test]
fn failures_are_counted_and_the_entry_stays() {
    let (f, a, _, tracker) = setup();
    let id = f
        .store
        .outbox_enqueue(a, &tracker, update(1), at(10))
        .unwrap()
        .id;
    assert!(f.store.outbox_fail(id, "offline").unwrap());
    assert!(f.store.outbox_fail(id, &"x".repeat(5000)).unwrap());
    let entry = &f.store.outbox_dequeue(&tracker, 10).unwrap()[0];
    assert_eq!(entry.attempts, 2);
    assert_eq!(entry.last_error.as_ref().unwrap().len(), 1024);
    assert!(
        !f.store
            .outbox_fail(OutboxId::from_raw(999), "gone")
            .unwrap()
    );
}

#[test]
fn enqueue_for_an_unknown_work_fails() {
    let (f, _, _, tracker) = setup();
    let err = f
        .store
        .outbox_enqueue(WorkId::from_raw(999), &tracker, update(1), at(1))
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { what: "work", .. }), "{err}");
}

#[test]
fn links_are_set_replaced_found_and_removed() {
    let (f, a, b, tracker) = setup();
    let remote = RemoteId::new("101").unwrap();
    let mut link = TrackerLink {
        work: a,
        tracker: tracker.clone(),
        remote_id: remote.clone(),
        status: Some(ListStatus::Planning),
        score: None,
        remote_progress: None,
        synced_at: None,
    };
    f.store.set_link(link.clone()).unwrap();
    link.status = Some(ListStatus::Current);
    link.score = Some(Score::new(85).unwrap());
    link.remote_progress = Some(12);
    link.synced_at = Some(at(50));
    f.store.set_link(link.clone()).unwrap();
    assert_eq!(f.store.links(a).unwrap(), [link.clone()]);
    assert_eq!(f.store.link(a, &tracker).unwrap(), Some(link.clone()));

    // The same entry linked from a second copy of the series.
    f.store
        .set_link(TrackerLink {
            work: b,
            ..link.clone()
        })
        .unwrap();
    assert_eq!(f.store.works_linked_to(&tracker, &remote).unwrap(), [a, b]);

    assert!(f.store.remove_link(a, &tracker).unwrap());
    assert!(!f.store.remove_link(a, &tracker).unwrap());
    assert_eq!(f.store.link(a, &tracker).unwrap(), None);
    assert_eq!(f.store.works_linked_to(&tracker, &remote).unwrap(), [b]);

    let err = f
        .store
        .set_link(TrackerLink {
            work: WorkId::from_raw(999),
            ..link
        })
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "{err}");
}

#[test]
fn none_keeps_the_pending_status_and_volumes() {
    let (f, a, _, tracker) = setup();
    let completed = ProgressUpdate {
        chapters: 10,
        volumes: Some(2),
        status: Some(ListStatus::Completed),
    };
    f.store
        .outbox_enqueue(a, &tracker, completed, at(10))
        .unwrap();
    let later = f
        .store
        .outbox_enqueue(a, &tracker, update(10), at(20))
        .unwrap();
    assert!(!later.applied, "an update that changes nothing is skipped");
    let more = f
        .store
        .outbox_enqueue(a, &tracker, update(11), at(30))
        .unwrap();
    assert!(more.applied);

    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, more.id);
    assert_eq!(
        pending[0].update,
        ProgressUpdate {
            chapters: 11,
            volumes: Some(2),
            status: Some(ListStatus::Completed),
        }
    );
}

#[test]
fn a_late_update_cannot_lower_or_overwrite_a_newer_one() {
    let (f, a, _, tracker) = setup();
    let newer = ProgressUpdate {
        chapters: 12,
        volumes: None,
        status: Some(ListStatus::Current),
    };
    let first = f.store.outbox_enqueue(a, &tracker, newer, at(100)).unwrap();
    let late = ProgressUpdate {
        chapters: 11,
        volumes: None,
        status: Some(ListStatus::Paused),
    };
    let skipped = f.store.outbox_enqueue(a, &tracker, late, at(90)).unwrap();
    assert_eq!(
        skipped,
        storage::Enqueued {
            id: first.id,
            applied: false
        }
    );
    let pending = &f.store.outbox_dequeue(&tracker, 10).unwrap()[0];
    assert_eq!(pending.update, newer);
    assert_eq!(pending.enqueued_at, at(100));

    // A late update still fills what the pending one lacks.
    let late_volumes = ProgressUpdate {
        chapters: 11,
        volumes: Some(3),
        status: None,
    };
    assert!(
        f.store
            .outbox_enqueue(a, &tracker, late_volumes, at(95))
            .unwrap()
            .applied
    );
    let pending = &f.store.outbox_dequeue(&tracker, 10).unwrap()[0];
    assert_eq!(pending.update.chapters, 12);
    assert_eq!(pending.update.volumes, Some(3));
    assert_eq!(pending.update.status, Some(ListStatus::Current));
    assert_eq!(pending.enqueued_at, at(100));

    // Even a newer update does not lower progress in the outbox.
    assert!(
        !f.store
            .outbox_enqueue(a, &tracker, update(5), at(200))
            .unwrap()
            .applied
    );
    assert_eq!(
        f.store.outbox_dequeue(&tracker, 10).unwrap()[0]
            .update
            .chapters,
        12
    );
}

fn done(at_ms: i64) -> domain::progress::ChapterProgress {
    domain::progress::ChapterProgress {
        page: 9,
        completed: true,
        updated_at: at(at_ms),
    }
}

#[test]
fn progress_and_its_update_are_written_together_or_not_at_all() {
    let (f, a, _, tracker) = setup();
    let chapter = f.store.chapters(a).unwrap()[0].id;
    let (recorded, queued) = f
        .store
        .set_progress_and_enqueue(chapter, done(20), Some(queue(&tracker, update(1))))
        .unwrap();
    assert!(recorded);
    assert!(queued.is_some_and(|q| q.applied));
    assert!(f.store.progress(chapter).unwrap().is_some());
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (pending[0].work().unwrap(), pending[0].update.chapters),
        (a, 1)
    );
    assert_eq!(pending[0].enqueued_at, at(20));

    // Older progress is not recorded, so nothing is queued with it.
    let (recorded, queued) = f
        .store
        .set_progress_and_enqueue(chapter, done(10), Some(queue(&tracker, update(5))))
        .unwrap();
    assert!(!recorded);
    assert_eq!(queued, None);
    assert_eq!(
        f.store.outbox_dequeue(&tracker, 10).unwrap()[0]
            .update
            .chapters,
        1
    );

    // An unknown chapter writes neither.
    let missing = domain::ids::ChapterId::from_raw(9_999);
    assert!(matches!(
        f.store
            .set_progress_and_enqueue(missing, done(30), Some(queue(&tracker, update(7)))),
        Err(Error::NotFound { .. })
    ));
    assert_eq!(
        f.store.outbox_dequeue(&tracker, 10).unwrap()[0]
            .update
            .chapters,
        1
    );
}

#[test]
fn resetting_attempts_gives_failed_entries_another_try() {
    let (f, a, b, tracker) = setup();
    let id = f
        .store
        .outbox_enqueue(a, &tracker, update(1), at(1))
        .unwrap()
        .id;
    f.store
        .outbox_enqueue(b, &tracker, update(2), at(2))
        .unwrap();
    f.store.outbox_fail(id, "refused").unwrap();
    f.store.outbox_fail(id, "refused").unwrap();
    assert_eq!(f.store.outbox_reset_attempts(&tracker).unwrap(), 1);
    let pending = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert!(pending.iter().all(|e| e.attempts == 0));
}

#[test]
fn a_failed_enqueue_rolls_the_progress_back() {
    let (f, a, _, tracker) = setup();
    let chapter = f.store.chapters(a).unwrap()[0].id;
    // Another connection makes every outbox insert fail.
    let conn = rusqlite::Connection::open(f.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON outbox BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(
        f.store
            .set_progress_and_enqueue(chapter, done(20), Some(queue(&tracker, update(1))))
            .is_err()
    );
    assert_eq!(f.store.progress(chapter).unwrap(), None, "nothing was kept");
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 0);
}

fn account(id: &str) -> AccountId {
    AccountId::new(id).unwrap()
}

fn link_to(work: WorkId, tracker: &TrackerKey) -> TrackerLink {
    TrackerLink {
        work,
        tracker: tracker.clone(),
        remote_id: RemoteId::new("101").unwrap(),
        status: Some(ListStatus::Current),
        score: Some(Score::new(70).unwrap()),
        remote_progress: Some(50),
        synced_at: Some(at(40)),
    }
}

fn pending(f: &Fixture, tracker: &TrackerKey) -> Vec<u32> {
    f.store
        .outbox_dequeue(tracker, 10)
        .unwrap()
        .iter()
        .map(|e| e.update.chapters)
        .collect()
}

#[test]
fn the_first_account_adopts_the_links_and_what_was_queued_before_it() {
    let (f, a, _, tracker) = setup();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(3), at(10))
        .unwrap();
    assert_eq!(f.store.tracker_owner(&tracker).unwrap(), None);

    let claim = f
        .store
        .claim_tracker(&tracker, &account("1"), at(20))
        .unwrap();
    assert_eq!(claim, Claim::Adopted);
    assert_eq!(
        f.store.tracker_owner(&tracker).unwrap(),
        Some(TrackerOwner {
            account: account("1"),
            since: None
        })
    );
    assert_eq!(
        f.store.link(a, &tracker).unwrap(),
        Some(link_to(a, &tracker))
    );
    assert_eq!(pending(&f, &tracker), [3]);
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 0);
    assert_eq!(
        f.store
            .claim_tracker(&tracker, &account("1"), at(30))
            .unwrap(),
        Claim::Same
    );
}

#[test]
fn a_claim_opens_the_session_and_a_sign_out_or_session_end_closes_it() {
    let (f, _, _, tracker) = setup();
    assert!(
        !f.store.tracker_session_open(&tracker).unwrap(),
        "no record"
    );
    f.store.set_signed_out(&tracker, false).unwrap();
    assert!(!f.store.tracker_session_open(&tracker).unwrap());

    for claim in [account("1"), account("1"), account("2")] {
        f.store.close_tracker_session(&tracker).unwrap();
        f.store.claim_tracker(&tracker, &claim, at(10)).unwrap();
        assert!(f.store.tracker_session_open(&tracker).unwrap(), "{claim:?}");
    }
    // Clearing a sign-out note, as a sign-in does, keeps it open.
    f.store.set_signed_out(&tracker, false).unwrap();
    assert!(f.store.tracker_session_open(&tracker).unwrap());
    // Noting a sign-out closes it in the same write.
    f.store.set_signed_out(&tracker, true).unwrap();
    assert!(!f.store.tracker_session_open(&tracker).unwrap());

    f.store
        .claim_tracker(&tracker, &account("2"), at(20))
        .unwrap();
    f.store.close_tracker_session(&tracker).unwrap();
    assert!(!f.store.tracker_session_open(&tracker).unwrap());
}

#[test]
fn another_account_gets_no_links_and_none_of_the_queued_changes() {
    let (f, a, b, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(50), at(10))
        .unwrap();
    // The sign-out note survives the switch.
    f.store.set_signed_out(&tracker, true).unwrap();

    let claim = f
        .store
        .claim_tracker(&tracker, &account("2"), at(20))
        .unwrap();
    assert_eq!(claim, Claim::Switched { from: account("1") });
    assert!(f.store.signed_out(&tracker).unwrap());
    assert_eq!(f.store.link(a, &tracker).unwrap(), None, "links reset");
    assert_eq!(pending(&f, &tracker), Vec::<u32>::new(), "held");
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 1);
    assert_eq!(
        f.store.tracker_owner(&tracker).unwrap().unwrap().since,
        Some(at(20))
    );

    // The new account's changes queue apart, even for the same work.
    f.store
        .outbox_enqueue(a, &tracker, update(2), at(30))
        .unwrap();
    f.store
        .outbox_enqueue(b, &tracker, update(4), at(31))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [2, 4]);

    // The first account back: only its own change comes out again.
    f.store
        .claim_tracker(&tracker, &account("1"), at(40))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [50]);
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 2);
}

#[test]
fn an_update_worked_out_for_one_account_is_held_after_a_switch() {
    let (f, a, _, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    f.store
        .claim_tracker(&tracker, &account("2"), at(6))
        .unwrap();
    // Worked out while account 1 owned the state, written after the switch.
    f.store
        .outbox_enqueue_for(a, &tracker, Some(&account("1")), update(9), at(7))
        .unwrap();
    assert_eq!(pending(&f, &tracker), Vec::<u32>::new());
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 1);
    // Worked out before any account signed in, written after a switch:
    // the first account's, as all reading before it is.
    f.store
        .outbox_enqueue_for(a, &tracker, None, update(8), at(8))
        .unwrap();
    assert_eq!(pending(&f, &tracker), Vec::<u32>::new());
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 1, "merged with 9");
    f.store
        .claim_tracker(&tracker, &account("1"), at(9))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [9], "sendable once it is back");
}

#[test]
fn an_update_from_before_any_account_waits_for_the_first_one() {
    let (f, a, _, tracker) = setup();
    f.store
        .outbox_enqueue_for(a, &tracker, None, update(4), at(7))
        .unwrap();
    f.store
        .claim_tracker(&tracker, &account("2"), at(8))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [4], "adopted with the rest");
}

#[test]
fn a_switch_comes_after_every_completion_stored_even_from_the_future() {
    let (f, a, _, tracker) = setup();
    let chapter = f.store.chapters(a).unwrap()[0].id;
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    // Read while the clock ran ahead.
    f.store
        .set_progress(
            chapter,
            domain::progress::ChapterProgress {
                page: 1,
                completed: true,
                updated_at: at(1_000),
            },
        )
        .unwrap();
    f.store
        .claim_tracker(&tracker, &account("2"), at(10))
        .unwrap();
    let since = f.store.tracker_owner(&tracker).unwrap().unwrap().since;
    assert_eq!(since, Some(at(1_001)));
    assert_eq!(
        f.store.highest_completed_since(a, since.unwrap()).unwrap(),
        None,
        "the first account's reading is not the second's"
    );
    // Without a completion ahead of it, the switch is now.
    f.store
        .claim_tracker(&tracker, &account("3"), at(5_000))
        .unwrap();
    assert_eq!(
        f.store.tracker_owner(&tracker).unwrap().unwrap().since,
        Some(at(5_000))
    );
}

#[test]
fn an_update_worked_out_before_any_account_goes_to_the_first_one() {
    let (f, a, _, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    f.store
        .outbox_enqueue_for(a, &tracker, None, update(9), at(7))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [9]);
}

#[test]
fn a_trackers_link_state_is_forgotten_and_its_links_and_queue_stay() {
    let (f, a, b, tracker) = setup();
    let other = TrackerKey::new("other").unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store.set_link(link_to(b, &tracker)).unwrap();
    f.store.set_link(link_to(a, &other)).unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(3), at(10))
        .unwrap();
    assert_eq!(f.store.clear_link_state(&tracker).unwrap(), 2);
    assert_eq!(
        f.store.link(a, &tracker).unwrap(),
        Some(TrackerLink {
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
            ..link_to(a, &tracker)
        })
    );
    assert_eq!(f.store.link(a, &other).unwrap(), Some(link_to(a, &other)));
    assert_eq!(pending(&f, &tracker), [3]);
}

#[test]
fn an_add_names_the_remote_work_and_asking_twice_queues_it_once() {
    let (f, _, _, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    let id = RemoteId::new("42").unwrap();
    let kind = domain::library::MediaKind::Anime;
    let first = f
        .store
        .outbox_enqueue_add(
            &tracker,
            &account("1"),
            kind,
            &id,
            ListStatus::Planning,
            at(10),
        )
        .unwrap();
    assert!(first.applied);
    let again = f
        .store
        .outbox_enqueue_add(
            &tracker,
            &account("1"),
            kind,
            &id,
            ListStatus::Planning,
            at(11),
        )
        .unwrap();
    assert!(!again.applied, "the same add twice is one add");
    assert_eq!(again.id, first.id);
    let rows = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.target,
        OutboxTarget::Remote {
            kind,
            id: id.clone()
        }
    );
    assert!(row.adds);
    assert_eq!(row.work(), None);
    assert_eq!(row.update.status, Some(ListStatus::Planning));
    assert_eq!(row.update.chapters, 0);

    // Another status replaces it, at the back of the queue.
    let other = f
        .store
        .outbox_enqueue_add(
            &tracker,
            &account("1"),
            kind,
            &id,
            ListStatus::Current,
            at(12),
        )
        .unwrap();
    assert!(other.applied);
    assert_ne!(other.id, first.id);
    let rows = f.store.outbox_dequeue(&tracker, 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].update.status, Some(ListStatus::Current));
}

#[test]
fn an_add_for_another_account_is_held_for_it() {
    let (f, _, _, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    let id = RemoteId::new("42").unwrap();
    let kind = domain::library::MediaKind::Manga;
    f.store
        .outbox_enqueue_add(
            &tracker,
            &account("1"),
            kind,
            &id,
            ListStatus::Planning,
            at(10),
        )
        .unwrap();
    f.store
        .claim_tracker(&tracker, &account("2"), at(20))
        .unwrap();
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 0);
    assert_eq!(f.store.outbox_held(&tracker).unwrap(), 1);
    f.store
        .claim_tracker(&tracker, &account("1"), at(30))
        .unwrap();
    assert_eq!(f.store.outbox_dequeue(&tracker, 10).unwrap().len(), 1);
}

/// A link moved to another entry takes nothing queued for the old one
/// with it: those changes were about that entry. Kept on the same entry,
/// or linked for the first time, the queue stays.
#[test]
fn moving_a_link_to_another_entry_drops_what_was_queued_for_the_old_one() {
    let (f, a, b, tracker) = setup();
    let other = TrackerKey::new("other").unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(3), at(1))
        .unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store
        .outbox_enqueue(b, &tracker, update(2), at(2))
        .unwrap();
    f.store.outbox_enqueue(a, &other, update(4), at(3)).unwrap();
    f.store.set_link(link_to(a, &other)).unwrap();
    assert_eq!(pending(&f, &tracker), [3, 2], "the same entry keeps it");

    f.store
        .set_link(TrackerLink {
            remote_id: RemoteId::new("202").unwrap(),
            ..link_to(a, &tracker)
        })
        .unwrap();
    assert_eq!(pending(&f, &tracker), [2], "only the moved work's row went");
    assert_eq!(
        pending(&f, &other),
        [4],
        "another tracker's link is its own"
    );
}

/// Moving a link drops only what the account that owns the state now
/// queued for the old entry. Another account's changes are held for it
/// and were never about this account's link (a switch resets the links):
/// when it signs in again they are all that is left of its reading.
#[test]
fn moving_a_link_keeps_another_accounts_held_changes() {
    let (f, a, _, tracker) = setup();
    f.store
        .claim_tracker(&tracker, &account("1"), at(5))
        .unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(50), at(10))
        .unwrap();
    f.store
        .claim_tracker(&tracker, &account("2"), at(20))
        .unwrap();
    f.store.set_link(link_to(a, &tracker)).unwrap();
    f.store
        .outbox_enqueue(a, &tracker, update(2), at(30))
        .unwrap();

    f.store
        .set_link(TrackerLink {
            remote_id: RemoteId::new("202").unwrap(),
            ..link_to(a, &tracker)
        })
        .unwrap();
    assert_eq!(pending(&f, &tracker), Vec::<u32>::new(), "its own row went");
    assert_eq!(
        f.store.outbox_held(&tracker).unwrap(),
        1,
        "the other's stays"
    );
    f.store
        .claim_tracker(&tracker, &account("1"), at(40))
        .unwrap();
    assert_eq!(pending(&f, &tracker), [50]);
}
