// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Looking for mpv again, and making the player again from new settings,
//! on a fake look that hands out scripted players. Fictional names only.

use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use domain::ids::ChapterId;
use gpui::{AppContext as _, Entity, TestAppContext};
use player::process::FindError;
use player::{Call, FakeMedia, FakePlayer, Player as _};

use super::fake::{Looks, at, setup, take};
use super::*;

struct Rig {
    services: Entity<Services>,
    events: async_channel::Receiver<Event>,
    looks: Arc<Looks>,
    dir: tempfile::TempDir,
}

/// Services with a library of two episodes of "Example Anime", whose
/// looks for mpv find it when `found`.
fn rig(found: bool, cx: &mut TestAppContext) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
    let work = dir.path().join("Anime/Example Anime");
    std::fs::create_dir_all(&work).unwrap();
    for n in ["01", "02"] {
        std::fs::write(
            work.join(format!("Example Anime - {n}.mkv")),
            crate::services::scan::video::tests::mkv(),
        )
        .unwrap();
    }
    store
        .upsert_library(
            crate::services::scan::scan(
                &dir.path().join("Anime"),
                &crate::services::scan::KnownFiles::new(),
            )
            .unwrap(),
            domain::time::Timestamp::from_millis(1_800_000_000_000),
        )
        .unwrap();
    let looks = Looks::new(found);
    let mut events = None;
    let services = cx.new(|_| {
        let mut s = Services::detached();
        events = Some(s.fake_player_looks(store, &looks));
        s
    });
    let events = events.unwrap();
    Rig {
        services,
        events,
        looks,
        dir,
    }
}

impl Rig {
    fn take(&self, look: bool, cx: &mut TestAppContext) {
        take(&self.services, &self.events, look, cx);
    }

    fn age(&self, cx: &mut TestAppContext) {
        self.services.update(cx, |s, _| s.age_player_look());
    }

    fn state(&self, cx: &mut TestAppContext) -> PlayerState {
        self.services.read_with(cx, |s, _| s.player_state().clone())
    }

    fn playback(&self, cx: &mut TestAppContext) -> Option<Arc<playback::Playback>> {
        self.services.read_with(cx, |s, _| s.playback.clone())
    }

    fn episode(&self) -> ChapterId {
        let store = Store::open(self.dir.path().join("library.sqlite3")).unwrap();
        let work = store.works(None).unwrap()[0].id;
        let mut chapters = store.chapters(work).unwrap();
        chapters.sort_by_key(|c| c.number);
        chapters[0].id
    }
}

fn opens(player: &FakePlayer) -> usize {
    player
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::Open { .. }))
        .count()
}

/// A look that ran out (a busy machine) is not the last word: Play
/// looks again and, mpv found, plays; but not right after a look, which
/// says mpv is needed at once.
#[gpui::test]
fn a_failed_look_is_tried_again_on_play_and_the_play_goes_ahead(cx: &mut TestAppContext) {
    let rig = rig(false, cx);
    let started = rig
        .services
        .update(cx, |s, _| s.start_playback(setup(true)));
    assert!(started);
    rig.take(true, cx);
    assert!(matches!(
        rig.state(cx),
        PlayerState::Missing(FindError::NoVersion)
    ));
    rig.services.read_with(cx, |s, _| {
        assert_eq!(s.mpv_candidate(), Some(at().as_path()));
    });

    // Within the gap: no look, the dialog.
    let episode = rig.episode();
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        assert_eq!(s.mpv_needed(), 1);
        assert!(matches!(
            s.play_failed(),
            Some(playback::PlaybackError::Player)
        ));
    });
    assert_eq!(rig.looks.setups().len(), 1, "not looked for again");

    // Later, with mpv there now: looked for, and the play waits for it.
    rig.age(cx);
    rig.looks.find(true);
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        assert_eq!(s.mpv_needed(), 1, "no dialog while it looks");
        assert!(s.play_failed().is_none());
        assert!(matches!(s.player_state(), PlayerState::Checking));
    });
    rig.take(true, cx);
    assert_eq!(rig.looks.setups().len(), 2);
    assert!(matches!(rig.state(cx), PlayerState::Ready { .. }));
    assert_eq!(opens(&rig.looks.player(0)), 1, "the play went ahead");
    rig.services.read_with(cx, |s, _| {
        assert_eq!(s.mpv_needed(), 1);
        assert!(s.play_failed().is_none());
    });
}

/// A play that waited for a look that still found nothing says mpv is
/// needed.
#[gpui::test]
fn a_play_waiting_for_a_look_that_fails_opens_the_dialog(cx: &mut TestAppContext) {
    let rig = rig(false, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    rig.age(cx);
    let episode = rig.episode();
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        assert_eq!(s.mpv_needed(), 0);
    });
    rig.take(true, cx);
    rig.services.read_with(cx, |s, _| {
        assert_eq!(s.mpv_needed(), 1);
        assert!(matches!(
            s.play_failed(),
            Some(playback::PlaybackError::Player)
        ));
    });
}

/// A screen's Play hears whether the look found mpv; right after a look
/// it is told nothing, and says mpv is needed itself.
#[gpui::test]
fn a_screens_play_hears_whether_mpv_was_found(cx: &mut TestAppContext) {
    let rig = rig(false, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    let heard = Rc::new(std::cell::RefCell::new(Vec::new()));
    let ask = |rig: &Rig, cx: &mut TestAppContext| {
        let heard = Rc::clone(&heard);
        rig.services.update(cx, |s, cx| {
            s.check_player_for_play(move |found, _| heard.borrow_mut().push(found), cx)
        })
    };
    assert!(!ask(&rig, cx), "within the gap");
    rig.age(cx);
    assert!(ask(&rig, cx));
    rig.take(true, cx);
    assert_eq!(*heard.borrow(), [false]);
    rig.age(cx);
    rig.looks.find(true);
    assert!(ask(&rig, cx));
    rig.take(true, cx);
    assert_eq!(*heard.borrow(), [false, true]);
}

/// "Check again" looks at once, but one look runs at a time; nothing is
/// looked for again while mpv is ready or before the first look.
#[gpui::test]
fn check_again_looks_at_once_one_look_at_a_time(cx: &mut TestAppContext) {
    let rig = rig(false, cx);
    rig.services.update(cx, |s, cx| {
        assert!(!s.recheck_player(Recheck::Asked, cx), "not started");
        s.start_playback(setup(true));
    });
    rig.take(true, cx);
    rig.services.update(cx, |s, cx| {
        assert!(!s.recheck_player(Recheck::Auto, cx), "within the gap");
        assert!(s.recheck_player(Recheck::Asked, cx));
        assert!(matches!(s.player_state(), PlayerState::Checking));
        assert!(s.recheck_player(Recheck::Asked, cx), "the one on its way");
    });
    rig.take(true, cx);
    assert_eq!(rig.looks.setups().len(), 2, "one look, not two");
    rig.looks.find(true);
    rig.services.update(cx, |s, cx| {
        assert!(matches!(s.player_state(), PlayerState::Missing(_)));
        assert!(s.recheck_player(Recheck::Asked, cx));
    });
    rig.take(true, cx);
    rig.services.update(cx, |s, cx| {
        assert!(matches!(s.player_state(), PlayerState::Ready { .. }));
        assert!(!s.recheck_player(Recheck::Asked, cx), "ready");
    });
    assert_eq!(rig.looks.setups().len(), 3);
}

/// A new mpv path makes the player again when nothing plays: the old
/// one is let go, and the new one is made from the new settings.
#[gpui::test]
fn new_settings_make_the_player_again_when_nothing_plays(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    let first = rig.playback(cx).expect("ready");
    assert!(
        !rig.services
            .update(cx, |s, _| s.start_playback(setup(true))),
        "the same settings"
    );
    assert_eq!(rig.looks.setups().len(), 1);
    let other = PlayerSetup {
        mpv: Some(std::path::PathBuf::from("/opt/other/bin/mpv")),
        ..setup(true)
    };
    assert!(
        rig.services
            .update(cx, |s, _| s.start_playback(other.clone()))
    );
    assert!(matches!(rig.state(cx), PlayerState::Checking));
    assert!(rig.playback(cx).is_none());
    assert!(rig.looks.player(0).events().is_closed(), "let go");
    rig.take(true, cx);
    let second = rig.playback(cx).expect("ready again");
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(rig.looks.setups()[1], other);
}

/// Choosing where video plays makes the player again, as a new mpv
/// path does: the new one is made from the new choice.
#[gpui::test]
fn where_video_plays_makes_the_player_again(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    let first = rig.playback(cx).expect("ready");
    for place in [
        crate::settings::player::VideoPlace::Separate,
        crate::settings::player::VideoPlace::InWindow,
    ] {
        let other = PlayerSetup {
            video: Some(place),
            ..setup(true)
        };
        assert!(
            rig.services
                .update(cx, |s, _| s.start_playback(other.clone())),
            "{place:?}"
        );
        rig.take(true, cx);
        assert_eq!(rig.looks.setups().last(), Some(&other));
    }
    let last = rig.playback(cx).expect("ready again");
    assert!(!Arc::ptr_eq(&first, &last));
    assert_eq!(rig.looks.setups().len(), 3);
}

/// Settings changed while a look is on its way: what it made is let go
/// and the look runs again from them.
#[gpui::test]
fn settings_changed_during_a_look_are_looked_for_again(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services.update(cx, |s, _| {
        assert!(s.start_playback(setup(true)));
        assert!(!s.start_playback(setup(false)), "the look on its way");
    });
    rig.take(true, cx);
    assert!(matches!(rig.state(cx), PlayerState::Checking));
    assert!(rig.looks.player(0).events().is_closed());
    rig.take(true, cx);
    assert!(matches!(rig.state(cx), PlayerState::Ready { .. }));
    assert_eq!(rig.looks.setups(), [setup(true), setup(false)]);
    assert_eq!(rig.looks.made(), 2);
}

/// While an episode plays, new settings wait: the next Play once
/// nothing plays makes the player again and plays on it.
#[gpui::test]
fn new_settings_wait_while_an_episode_plays(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    let first = rig.looks.player(0);
    first.script(FakeMedia::lasting(60.0));
    let episode = rig.episode();
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
    });
    cx.run_until_parked();
    let playback = rig.playback(cx).unwrap();
    assert!(playback.playing().is_some(), "it plays");
    assert!(
        !rig.services
            .update(cx, |s, _| s.start_playback(setup(false)))
    );
    assert!(matches!(rig.state(cx), PlayerState::Ready { .. }));
    assert!(!first.events().is_closed(), "kept while it plays");

    // A Play while it plays still plays on it.
    first.script(FakeMedia::lasting(60.0));
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
    });
    cx.run_until_parked();
    assert_eq!(opens(&first), 2);
    assert_eq!(rig.looks.setups().len(), 1);

    // Stopped, the next Play makes it again from the new settings.
    rig.services.update(cx, |s, _| s.stop_playing());
    let deadline = Instant::now() + Duration::from_secs(10);
    while playback.playing().is_some() {
        assert!(Instant::now() < deadline, "it stops");
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.take(false, cx);
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        assert!(matches!(s.player_state(), PlayerState::Checking));
    });
    rig.take(true, cx);
    assert_eq!(rig.looks.setups()[1], setup(false));
    assert_eq!(opens(&rig.looks.player(1)), 1, "played on the new player");
    assert_eq!(opens(&first), 2);
}

/// Settings changed during a look, then Play: the play waits for the
/// look, which is redone from the new settings; one look at a time, one
/// player kept, and the play goes to it.
#[gpui::test]
fn play_during_a_look_for_old_settings_waits_for_the_new_one(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    let other = PlayerSetup {
        mpv: Some(std::path::PathBuf::from("/opt/other/bin/mpv")),
        ..setup(true)
    };
    let episode = rig.episode();
    // The redone look answers only once the test saw it under way.
    rig.looks.hold_from(1);
    rig.services.update(cx, |s, cx| {
        assert!(s.start_playback(setup(true)));
        assert!(!s.start_playback(other.clone()));
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        assert!(matches!(s.player_state(), PlayerState::Checking));
        assert_eq!(s.mpv_needed(), 0);
    });
    rig.take(true, cx);
    assert!(matches!(rig.state(cx), PlayerState::Checking), "redone");
    rig.looks.release();
    rig.take(true, cx);
    assert!(matches!(rig.state(cx), PlayerState::Ready { .. }));
    assert_eq!(rig.looks.setups(), [setup(true), other], "one at a time");
    assert_eq!(rig.looks.made(), 2);
    let (old, new) = (rig.looks.player(0), rig.looks.player(1));
    assert!(old.events().is_closed(), "the old one let go");
    assert!(!new.events().is_closed(), "the new one kept");
    assert_eq!(opens(&old), 0);
    assert_eq!(opens(&new), 1, "played on the new player");
}

/// A play handed to playback but not yet opened counts as playing: new
/// settings then wait instead of letting its player go.
#[gpui::test]
fn a_play_on_its_way_keeps_its_player(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    let episode = rig.episode();
    rig.services.update(cx, |s, cx| {
        s.play_chapter(episode, "Example Anime – 1".into(), cx);
        // The play has not run yet: the playback knows nothing of it.
        assert!(s.playback.as_ref().unwrap().playing().is_none());
        assert!(!s.start_playback(setup(false)), "kept for the play");
        assert!(matches!(s.player_state(), PlayerState::Ready { .. }));
    });
    cx.run_until_parked();
    let first = rig.looks.player(0);
    assert!(!first.events().is_closed());
    assert_eq!(opens(&first), 1, "the play was not lost");
    assert_eq!(rig.looks.setups().len(), 1);
    rig.services.read_with(cx, |s, _| {
        assert_eq!(s.plays_in_flight.load(Ordering::Acquire), 0, "ended");
    });
}

/// A play that fails still ends its count.
#[gpui::test]
fn a_failed_play_ends_its_count(cx: &mut TestAppContext) {
    let rig = rig(true, cx);
    rig.services
        .update(cx, |s, _| s.start_playback(setup(true)));
    rig.take(true, cx);
    rig.services.update(cx, |s, cx| {
        s.play_chapter(ChapterId::from_raw(999), "Example Anime – 9".into(), cx);
        assert_eq!(s.plays_in_flight.load(Ordering::Acquire), 1);
    });
    rig.take(false, cx);
    rig.services.update(cx, |s, _| {
        assert!(s.play_failed().is_some());
        assert_eq!(s.plays_in_flight.load(Ordering::Acquire), 0);
        assert!(s.start_playback(setup(false)), "idle again: made again");
    });
}
