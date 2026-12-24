// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, Instant};

use super::{Action, HOLD_LIMIT, Machine, Rect, Stack, WATCHDOG};

/// Frames are numbers; odd ones never poll readable.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the machine's readiness callback takes a reference"
)]
fn readable(frame: &u32) -> bool {
    frame.is_multiple_of(2)
}

fn nothing(actions: &[Action<u32>]) {
    assert_eq!(actions, []);
}

const AREA: Rect = Rect {
    x: 10,
    y: 20,
    width: 640,
    height: 360,
};

/// A live machine, placed, with frame `first` on screen from slot 0.
fn showing(first: u32) -> (Machine<u32>, Instant) {
    let now = Instant::now();
    let mut m = Machine::default();
    assert!(m.begin().iter().all(|a| *a == Action::DestroyBuffers));
    let placed = m.place(AREA, now, &readable);
    assert_eq!(placed, vec![Action::Place(AREA)]);
    assert_eq!(m.frame(0, first, true), vec![Action::Import(0)]);
    assert_eq!(m.waiting(0), Some(&first));
    assert_eq!(m.created(0, &readable), vec![Action::Show(0)]);
    assert!(m.mapped());
    (m, now)
}

fn released(actions: &[Action<u32>]) -> Vec<u32> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Release(f) => Some(*f),
            _ => None,
        })
        .collect()
}

#[test]
fn a_slot_is_imported_once_and_its_frame_waits_for_it() {
    let (mut m, _) = showing(2);
    // The next frame of slot 0, once it is back, needs no import.
    assert_eq!(m.released(0), vec![Action::Release(2)]);
    assert_eq!(m.frame(0, 4, true), vec![Action::Show(0)]);
    // Another slot does, once.
    assert_eq!(m.frame(1, 6, true), vec![Action::Import(1)]);
    // A newer frame while it imports replaces the waiting one.
    assert_eq!(m.frame(1, 8, true), vec![Action::Release(6)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
    // A second `created` for the slot is ignored.
    nothing(&m.created(1, &readable));
    assert_eq!(m.stats().imported, 2);
}

#[test]
fn a_frame_goes_back_when_the_compositor_releases_its_buffer() {
    let (mut m, _) = showing(2);
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
    // Frame 2 is still the compositor's until slot 0 is released.
    assert_eq!(m.released(0), vec![Action::Release(2)]);
    nothing(&m.released(0));
    assert_eq!(m.released(1), vec![Action::Release(4)]);
}

#[test]
fn a_frame_that_is_not_readable_is_never_committed() {
    let (mut m, _) = showing(2);
    assert_eq!(m.frame(0, 3, false), vec![Action::Release(3)]);
    // Nor after its import.
    assert_eq!(m.frame(1, 5, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Release(5)]);
    assert_eq!(m.stats().not_ready, 2);
    assert_eq!(m.stats().shown, 1);
}

#[test]
fn a_geometry_change_holds_frames_until_gpui_presents_it() {
    let (mut m, now) = showing(2);
    let bigger = Rect {
        width: 1280,
        height: 720,
        ..AREA
    };
    let actions = m.place(bigger, now, &readable);
    assert_eq!(
        actions,
        vec![
            Action::SetSync,
            Action::Place(bigger),
            Action::AppliedFeedback(2)
        ]
    );
    // Held: straight back.
    assert_eq!(m.frame(0, 4, true), vec![Action::Release(4)]);
    // The same geometry again is nothing.
    nothing(&m.place(bigger, now, &readable));
    // An older change's feedback does not end it.
    nothing(&m.applied(1));
    assert_eq!(m.applied(2), vec![Action::SetDesync]);
    assert_eq!(m.frame(1, 6, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
    assert_eq!(m.stats().held, 1);
}

#[test]
fn a_change_during_a_hold_moves_the_hold_to_it() {
    let (mut m, now) = showing(2);
    let a = Rect { width: 700, ..AREA };
    let b = Rect { width: 800, ..AREA };
    let _ = m.place(a, now, &readable);
    let second = m.place(b, now, &readable);
    // No second sync request, and feedback for the newest change.
    assert!(!second.contains(&Action::SetSync));
    assert_eq!(second.last(), Some(&Action::AppliedFeedback(3)));
    nothing(&m.applied(2));
    assert_eq!(m.applied(3), vec![Action::SetDesync]);
}

#[test]
fn a_hold_ends_by_itself() {
    let (mut m, now) = showing(2);
    let _ = m.place(Rect { width: 700, ..AREA }, now, &readable);
    nothing(&m.tick(now + HOLD_LIMIT / 2, &readable));
    assert_eq!(m.tick(now + HOLD_LIMIT, &readable), vec![Action::SetDesync]);
    assert_eq!(m.stats().hold_timeouts, 1);
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
}

#[test]
fn no_sync_mode_while_the_buffer_on_screen_is_not_readable() {
    // Frame 2 was readable when committed; its buffer stops being
    // readable (the helper renders into it again, against the rules).
    let (mut m, now) = showing(2);
    let not_now = |_: &u32| false;
    let actions = m.place(Rect { width: 700, ..AREA }, now, &not_now);
    assert!(!actions.contains(&Action::SetSync), "{actions:?}");
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, Action::AppliedFeedback(_)))
    );
    assert_eq!(m.stats().sync_skipped, 1);
    // No hold: frames still show.
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
}

#[test]
fn an_empty_area_unmaps_and_its_frame_goes_back_only_on_release() {
    let (mut m, now) = showing(2);
    let gone = Rect { width: 0, ..AREA };
    let actions = m.place(gone, now, &readable);
    assert!(
        actions.contains(&Action::Hide { x: 10, y: 20 }),
        "{actions:?}"
    );
    assert!(!m.mapped());
    // Nothing shows while there is no area.
    let _ = m.applied(2);
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Release(4)]);
    assert_eq!(m.stats().unmapped, 1);
    // Back: nothing is attached again, so the subsurface stays unmapped
    // until the next frame.
    assert_eq!(m.place(AREA, now, &readable), vec![Action::Place(AREA)]);
    assert!(!m.mapped());
    // The unmapping commit's release comes late, after the area is back:
    // frame 2 is on no screen, so it goes back.
    assert_eq!(m.released(0), vec![Action::Release(2)]);
    // The next frame maps it, through the readiness check.
    assert_eq!(m.frame(1, 6, false), vec![Action::Release(6)]);
    assert!(!m.mapped());
    assert_eq!(m.frame(1, 8, true), vec![Action::Show(1)]);
    assert!(m.mapped());
}

#[test]
fn every_buffer_not_yet_released_must_be_readable() {
    // Frame 2 (slot 0) is still the compositor's while frame 4 (slot 1)
    // is the newest.
    let (mut m, now) = showing(2);
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.created(1, &readable), vec![Action::Show(1)]);
    let old_stalls = |f: &u32| *f != 2;
    // No sync mode: the older buffer is not readable.
    let actions = m.place(Rect { width: 700, ..AREA }, now, &old_stalls);
    assert!(!actions.contains(&Action::SetSync), "{actions:?}");
    assert_eq!(m.stats().sync_skipped, 1);
    // And the watchdog counts it too.
    let _ = m.painted(now);
    let actions = m.tick(now + WATCHDOG, &old_stalls);
    assert_eq!(actions.first(), Some(&Action::Kill), "{actions:?}");
    // Once released, it no longer counts.
    let (mut m, now) = showing(2);
    let _ = m.frame(1, 4, true);
    let _ = m.created(1, &readable);
    let _ = m.released(0);
    let actions = m.place(Rect { width: 700, ..AREA }, now, &old_stalls);
    assert_eq!(actions.first(), Some(&Action::SetSync));
    assert_eq!(m.stats().holds, 1);
}

#[test]
fn frames_before_any_area_go_back() {
    let mut m = Machine::default();
    let _ = m.begin();
    assert_eq!(m.frame(0, 2, true), vec![Action::Import(0)]);
    assert_eq!(m.created(0, &readable), vec![Action::Release(2)]);
    assert!(!m.mapped());
}

#[test]
fn the_watchdog_kills_a_helper_whose_buffer_stalls_gpui() {
    let (mut m, now) = showing(2);
    assert_eq!(m.painted(now), vec![Action::ParentFeedback]);
    // One request at a time: the one GPUI's stalled commit carries.
    nothing(&m.painted(now + Duration::from_millis(16)));
    let stuck = |_: &u32| false;
    nothing(&m.tick(now + WATCHDOG / 2, &stuck));
    let actions = m.tick(now + WATCHDOG, &stuck);
    assert_eq!(actions.first(), Some(&Action::Kill), "{actions:?}");
    assert!(actions.contains(&Action::Unmap));
    assert!(actions.contains(&Action::DestroyBuffers));
    assert_eq!(released(&actions), vec![2]);
    assert!(!m.live() && !m.mapped());
    assert_eq!(m.stats().killed, 1);
    // Once: what comes after goes straight back.
    nothing(&m.tick(now + WATCHDOG * 2, &stuck));
    assert_eq!(m.frame(0, 4, true), vec![Action::Release(4)]);
}

#[test]
fn the_watchdog_spares_a_readable_buffer_and_presented_frames() {
    let (mut m, now) = showing(2);
    let _ = m.painted(now);
    // GPUI's frame is late (a hidden window), but the buffer on screen
    // cannot be what holds it.
    nothing(&m.tick(now + WATCHDOG * 3, &readable));
    // Presented: the next frame is timed from its own paint.
    m.parent_presented();
    let later = now + WATCHDOG * 3;
    assert_eq!(m.painted(later), vec![Action::ParentFeedback]);
    nothing(&m.tick(later + WATCHDOG / 2, &|_| false));
    assert_eq!(m.stats().killed, 0);
}

#[test]
fn the_watchdog_ends_a_hold_too() {
    let (mut m, now) = showing(2);
    let _ = m.painted(now);
    // A geometry change just before: its hold has not run out.
    let late = now + WATCHDOG.saturating_sub(HOLD_LIMIT / 2);
    let _ = m.place(Rect { width: 700, ..AREA }, late, &readable);
    let actions = m.tick(now + WATCHDOG, &|_| false);
    assert!(actions.contains(&Action::Kill));
    assert_eq!(m.stats().hold_timeouts, 0);
    // Back in desync mode, so that GPUI's commits stop waiting.
    assert!(actions.contains(&Action::SetDesync));
}

#[test]
fn a_buffer_the_compositor_refuses_kills_the_helper() {
    let mut m = Machine::default();
    let _ = m.begin();
    let _ = m.place(AREA, Instant::now(), &readable);
    assert_eq!(m.frame(0, 2, true), vec![Action::Import(0)]);
    let actions = m.failed(0);
    assert_eq!(actions.first(), Some(&Action::Kill));
    assert_eq!(released(&actions), vec![2]);
    assert!(!m.live());
    // A stray `failed` later is nothing.
    nothing(&m.failed(0));
}

#[test]
fn the_end_of_a_session_unmaps_and_hands_everything_back() {
    let (mut m, _) = showing(2);
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    let actions = m.end();
    assert!(actions.contains(&Action::Unmap));
    let mut back = released(&actions);
    back.sort_unstable();
    assert_eq!(back, vec![2, 4]);
    assert_eq!(m.frame(0, 6, true), vec![Action::Release(6)]);
    // A new session imports again.
    let _ = m.begin();
    assert_eq!(m.frame(0, 8, true), vec![Action::Import(0)]);
}

#[test]
fn a_new_pool_imports_every_slot_again() {
    let (mut m, _) = showing(2);
    let actions = m.reset();
    assert_eq!(actions.first(), Some(&Action::DestroyBuffers));
    assert_eq!(released(&actions), vec![2]);
    assert_eq!(m.frame(0, 4, true), vec![Action::Import(0)]);
}

#[test]
fn the_frame_a_show_commits_is_the_one_whose_presentation_is_reported() {
    // Frame 2 shows in slot 0: its report goes with that commit.
    let (mut m, _) = showing(2);
    assert_eq!(m.shown_mut(0), Some(&mut 2));
    // A frame that is not readable is never committed: nothing in its
    // slot to report from, so its report is dropped, "not shown".
    assert_eq!(m.frame(1, 4, true), vec![Action::Import(1)]);
    assert_eq!(m.shown_mut(1), None, "only waiting");
    assert_eq!(m.created(1, &|f: &u32| *f != 4), vec![Action::Release(4)]);
    assert_eq!(m.shown_mut(1), None);
    // The next one shows, and it is the one in the slot.
    assert_eq!(m.frame(1, 6, true), vec![Action::Show(1)]);
    assert_eq!(m.shown_mut(1), Some(&mut 6));
    // Released: gone, so a late feedback has nothing of it to touch.
    assert_eq!(m.released(1), vec![Action::Release(6)]);
    assert_eq!(m.shown_mut(1), None);
    assert_eq!(m.shown_mut(super::POOL), None);
}

#[test]
fn a_change_of_stack_goes_with_the_geometry_in_one_hold() {
    let (mut m, now) = showing(2);
    let corner = Rect {
        x: 900,
        y: 400,
        width: 360,
        height: 202,
    };
    // Above, in the corner: one batch, in sync mode, the stacking before
    // the position, both applied with GPUI's next commit.
    let actions = m.place_stacked(corner, Stack::Above, now, &readable);
    assert_eq!(
        actions,
        vec![
            Action::SetSync,
            Action::Stack(Stack::Above),
            Action::Place(corner),
            Action::AppliedFeedback(2)
        ]
    );
    assert_eq!(m.frame(0, 4, true), vec![Action::Release(4)], "held");
    assert_eq!(m.applied(2), vec![Action::SetDesync]);
    // The same again is nothing; the same rect below is a change.
    nothing(&m.place_stacked(corner, Stack::Above, now, &readable));
    let back = m.place(corner, now, &readable);
    assert_eq!(
        back,
        vec![
            Action::SetSync,
            Action::Stack(Stack::Below),
            Action::Place(corner),
            Action::AppliedFeedback(3)
        ]
    );
    let stats = m.stats();
    assert_eq!((stats.placed, stats.restacked, stats.holds), (3, 2, 2));
}

#[test]
fn a_stack_change_rides_a_hold_and_an_unmapped_surface_needs_none() {
    let (mut m, now) = showing(2);
    let _ = m.place(Rect { width: 700, ..AREA }, now, &readable);
    // During the hold: no second sync, the stacking still goes out.
    let actions = m.place_stacked(AREA, Stack::Above, now, &readable);
    assert_eq!(
        actions,
        vec![
            Action::Stack(Stack::Above),
            Action::Place(AREA),
            Action::AppliedFeedback(3)
        ]
    );
    // Not mapped: no hold, the stacking and the unmapping commit.
    let mut fresh = Machine::<u32>::default();
    let _ = fresh.begin();
    let gone = Rect { width: 0, ..AREA };
    assert_eq!(
        fresh.place_stacked(gone, Stack::Above, now, &readable),
        vec![Action::Stack(Stack::Above), Action::Hide { x: 10, y: 20 }]
    );
}
