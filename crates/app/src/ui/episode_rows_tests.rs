// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use domain::{
    episode::PlaybackPosition,
    ids::{ChapterId, DownloadId},
};
use gpui::SharedString;

use super::*;

/// Episodes 1 to `n` as the tracker lists them: the first `watched`
/// done, the one after next, those from `out_from` not out yet.
fn base(n: u32, watched: u32, out_from: Option<u32>) -> Vec<Row> {
    (1..=n)
        .map(|i| Row {
            number: Some(i),
            shown: i.to_string().into(),
            title: format!("Episode {i}").into(),
            date: None,
            state: if i <= watched {
                State::Done
            } else if out_from.is_some_and(|o| i >= o) {
                State::NotAired
            } else if i == watched + 1 {
                State::Next
            } else {
                State::Open
            },
            note: None,
            chapter: None,
            watch: Watch::default(),
        })
        .collect()
}

fn at(pos_s: u64, dur_s: u64) -> Option<PlaybackPosition> {
    PlaybackPosition::from_millis(pos_s * 1000, dur_s * 1000).ok()
}

fn disk(id: i64, number: Option<u32>, watched: bool, position: Option<PlaybackPosition>) -> OnDisk {
    OnDisk {
        chapter: ChapterId::from_raw(id),
        number,
        shown: number.map_or_else(SharedString::default, |n| n.to_string().into()),
        title: format!("file {id}").into(),
        watched,
        position,
    }
}

fn cached(number: u32, watched: bool, position: Option<PlaybackPosition>) -> InCache {
    InCache {
        download: DownloadId::from_raw(7),
        file: number,
        number,
        watched,
        position,
    }
}

fn say(note: Note) -> SharedString {
    match note {
        Note::Next { secs } => format!("next {secs}").into(),
        Note::Cached => "cached".into(),
        Note::Streaming { received } => format!("streaming {received:?}").into(),
    }
}

fn build(facts: Facts<'_>) -> Vec<Row> {
    episode_rows(facts, &say)
        .into_iter()
        .map(|i| i.row().unwrap().clone())
        .collect()
}

fn facts<'a>(base: Vec<Row>, disk: &'a [OnDisk], cache: &'a [InCache]) -> Facts<'a> {
    Facts {
        base,
        disk,
        cache,
        live: None,
        remote: true,
    }
}

fn states(rows: &[Row]) -> Vec<State> {
    rows.iter().map(|r| r.state).collect()
}

#[test]
fn rows_play_the_file_the_stream_or_a_pick_and_find_only_what_is_missing() {
    let d = [disk(11, Some(1), false, None)];
    let c = [cached(2, false, None)];
    let rows = build(facts(base(4, 0, Some(4)), &d, &c));
    assert_eq!(
        rows[0].watch.play,
        Some(Play::Chapter(ChapterId::from_raw(11)))
    );
    assert_eq!(rows[0].chapter, Some(ChapterId::from_raw(11)));
    assert_eq!(
        rows[1].watch.play,
        Some(Play::Cached {
            download: DownloadId::from_raw(7),
            file: 2
        })
    );
    assert_eq!(rows[1].note.as_deref(), Some("cached"));
    assert_eq!(rows[2].watch.play, Some(Play::Episode(3)));
    assert_eq!(rows[3].watch.play, None, "not out yet");
    let find: Vec<bool> = rows.iter().map(|r| r.watch.find).collect();
    assert_eq!(find, [false, false, true, false]);
    assert_eq!(rows[0].note, None, "a library file has no chip");
    assert_eq!(rows[2].chapter, None);
}

#[test]
fn a_work_with_no_tracker_entry_plays_only_what_is_on_disk() {
    let d = [disk(11, Some(1), false, None)];
    let mut f = facts(base(2, 0, None), &d, &[]);
    f.remote = false;
    let rows = build(f);
    assert_eq!(rows[1].watch.play, None);
    assert!(!rows[1].watch.find);
    assert!(!rows[0].watch.releases, "no entry: no release list");
}

#[test]
fn an_episode_on_disk_or_cached_offers_its_other_releases() {
    let d = [disk(11, Some(1), true, None), disk(12, None, false, None)];
    let c = [cached(2, false, None)];
    let rows = build(facts(base(4, 0, Some(4)), &d, &c));
    let releases: Vec<bool> = rows.iter().map(|r| r.watch.releases).collect();
    // On disk, cached, missing (Find instead), not out yet, no number.
    assert_eq!(releases, [true, true, false, false, false]);
}

#[test]
fn watched_here_moves_the_next_row() {
    let d = [
        disk(11, Some(1), true, None),
        disk(12, Some(2), false, None),
    ];
    let c = [cached(3, true, None)];
    let rows = build(facts(base(5, 0, None), &d, &c));
    assert_eq!(
        states(&rows),
        [
            State::Done,
            State::Open,
            State::Done,
            State::Next,
            State::Open
        ]
    );
}

#[test]
fn the_next_row_skips_what_is_not_out_and_stays_unset_when_all_is() {
    let rows = build(facts(base(3, 2, Some(3)), &[], &[]));
    assert_eq!(states(&rows), [State::Done, State::Done, State::NotAired]);
    let rows = build(facts(base(3, 0, None), &[], &[]));
    assert_eq!(states(&rows)[0], State::Next, "the tracker's next stays");
}

#[test]
fn a_partly_watched_episode_has_its_bar_and_the_next_row_its_time() {
    let d = [
        disk(11, Some(1), true, at(1400, 1420)),
        disk(12, Some(2), false, at(760, 1420)),
        disk(13, Some(3), false, at(0, 1420)),
    ];
    let rows = build(facts(base(3, 0, None), &d, &[]));
    assert_eq!(rows[0].watch.resume, None, "watched: no bar");
    assert_eq!(rows[1].watch.resume, Some(535));
    assert_eq!(rows[1].state, State::Next);
    assert_eq!(rows[1].note.as_deref(), Some("next 760"));
    assert_eq!(rows[2].watch.resume, None, "at the start: no bar");
    let resumes: Vec<_> = rows.iter().map(|r| r.watch.at_secs).collect();
    assert_eq!(resumes, [None, Some(760), None]);
}

#[test]
fn with_nothing_watched_the_partly_watched_row_is_next() {
    let c = [cached(3, false, at(100, 1000))];
    let rows = build(facts(base(4, 0, None), &[], &c));
    assert_eq!(
        states(&rows),
        [State::Open, State::Open, State::Next, State::Open]
    );
    assert_eq!(rows[2].note.as_deref(), Some("next 100"));
    // A partly watched row that is not next keeps its bar, not the time.
    let c = [cached(3, false, at(100, 1000))];
    let rows = build(facts(base(4, 1, None), &[], &c));
    assert_eq!(rows[1].state, State::Next);
    assert_eq!(rows[2].watch.resume, Some(100));
    assert_eq!(rows[2].note.as_deref(), Some("cached"));
}

#[test]
fn what_plays_shows_the_players_position_and_a_stream_its_state() {
    let d = [disk(11, Some(1), false, at(10, 1000))];
    let c = [cached(2, false, None)];
    let mut f = facts(base(3, 0, None), &d, &c);
    f.live = Some(Live {
        play: Play::Chapter(ChapterId::from_raw(11)),
        at: Some(420),
        received: None,
    });
    let rows = build(f);
    assert_eq!(rows[0].watch.resume, Some(420));
    assert!(!rows[0].watch.live, "a library file is not a stream");
    let mut f = facts(base(3, 0, None), &d, &c);
    f.live = Some(Live {
        play: Play::Cached {
            download: DownloadId::from_raw(7),
            file: 2,
        },
        at: Some(130),
        received: Some(38),
    });
    let rows = build(f);
    assert!(rows[1].watch.live);
    assert_eq!(rows[1].watch.resume, Some(130));
    assert_eq!(rows[1].note.as_deref(), Some("streaming Some(38)"));
    assert_eq!(rows[0].watch.resume, Some(10), "the saved position");
    assert!(!rows[0].watch.live && !rows[2].watch.live);
}

#[test]
fn files_no_row_has_come_after_by_number_the_unnumbered_last() {
    let d = [
        disk(20, None, false, None),
        disk(14, Some(14), false, None),
        disk(13, Some(13), false, None),
        disk(11, Some(1), false, None),
        disk(21, Some(1), false, None),
    ];
    let rows = build(facts(base(2, 0, None), &d, &[]));
    let shown: Vec<_> = rows.iter().map(|r| r.shown.to_string()).collect();
    assert_eq!(shown, ["1", "2", "1", "13", "14", ""]);
    assert_eq!(rows[0].chapter, Some(ChapterId::from_raw(11)));
    assert_eq!(rows[2].chapter, Some(ChapterId::from_raw(21)));
    assert_eq!(rows[5].title, "file 20");
    // With no rows at all, the files alone.
    let rows = build(facts(Vec::new(), &d[..2], &[]));
    let shown: Vec<_> = rows.iter().map(|r| r.shown.to_string()).collect();
    assert_eq!(shown, ["14", ""]);
    assert!(rows.iter().all(|r| !r.watch.find));
}

#[test]
fn a_file_on_disk_wins_over_a_cached_stream_of_the_same_episode() {
    let d = [disk(11, Some(2), false, None)];
    let c = [cached(2, true, at(5, 10))];
    let rows = build(facts(base(2, 0, None), &d, &c));
    assert_eq!(
        rows[1].watch.play,
        Some(Play::Chapter(ChapterId::from_raw(11)))
    );
    assert_eq!(
        rows[1].state,
        State::Open,
        "the cache's watched is not the file's"
    );
    assert_eq!(rows[1].note, None);
}

#[test]
fn thousandths_are_clamped_and_none_at_the_start() {
    assert_eq!(thousandths(at(0, 10).unwrap()), None);
    assert_eq!(thousandths(at(10, 10).unwrap()), Some(1000));
    assert_eq!(thousandths(at(1, 3).unwrap()), Some(333));
}

#[test]
fn a_watched_file_no_row_has_does_not_take_the_next_row_away() {
    // Episode 0 (a prologue) and a file past the count, both watched:
    // the next of the entry's own episodes is still the one after 2.
    let d = [
        disk(30, Some(0), true, None),
        disk(31, Some(13), true, None),
    ];
    let rows = build(facts(base(12, 2, None), &d, &[]));
    assert_eq!(rows[2].state, State::Next, "{:?}", states(&rows));
    // With no rows of the entry's, the files alone still lead on.
    let d = [
        disk(30, Some(0), true, None),
        disk(31, Some(1), false, None),
    ];
    let rows = build(facts(Vec::new(), &d, &[]));
    assert_eq!(states(&rows), [State::Done, State::Next]);
}
