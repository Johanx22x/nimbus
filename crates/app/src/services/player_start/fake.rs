// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A fake look for mpv, for tests: it finds mpv or not as told, and
//! hands out scripted players.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{Entity, TestAppContext};
use player::FakePlayer;
use player::process::{FindError, MIN_VERSION};
use storage::Store;

use super::{MadePlayer, MakePlayer, RECHECK_GAP};
use crate::services::{PlayerSetup, PlayerState, Services, worker::Event};

/// Where the fake finds mpv.
pub(crate) fn at() -> PathBuf {
    PathBuf::from("/opt/player/bin/mpv")
}

/// The fake look: whether it finds mpv, and what it was asked and made.
#[derive(Default)]
pub(crate) struct Looks {
    found: Mutex<bool>,
    setups: Mutex<Vec<PlayerSetup>>,
    players: Mutex<Vec<Arc<FakePlayer>>>,
}

impl Looks {
    /// A look that finds mpv when `found`.
    pub(crate) fn new(found: bool) -> Arc<Self> {
        let looks = Arc::new(Self::default());
        looks.find(found);
        looks
    }

    /// From now on, finds mpv when `found`.
    pub(crate) fn find(&self, found: bool) {
        *self.found.lock().unwrap() = found;
    }

    /// The settings of each look so far.
    pub(crate) fn setups(&self) -> Vec<PlayerSetup> {
        self.setups.lock().unwrap().clone()
    }

    /// The `ix`th player made.
    pub(crate) fn player(&self, ix: usize) -> Arc<FakePlayer> {
        Arc::clone(&self.players.lock().unwrap()[ix])
    }

    /// How many players were made.
    pub(crate) fn made(&self) -> usize {
        self.players.lock().unwrap().len()
    }

    fn make(self: &Arc<Self>) -> Arc<MakePlayer> {
        let looks = Arc::clone(self);
        Arc::new(move |setup: &PlayerSetup| {
            looks.setups.lock().unwrap().push(setup.clone());
            if !*looks.found.lock().unwrap() {
                return (Some(at()), Err(PlayerState::Missing(FindError::NoVersion)));
            }
            let fake = Arc::new(FakePlayer::new());
            looks.players.lock().unwrap().push(Arc::clone(&fake));
            (
                Some(at()),
                Ok(MadePlayer {
                    version: MIN_VERSION,
                    path: at(),
                    player: fake,
                }),
            )
        })
    }
}

/// Settings for the fake: nothing of them is used but to compare.
pub(crate) fn setup(hwdec: bool) -> PlayerSetup {
    PlayerSetup {
        mpv: None,
        runtime_dir: PathBuf::from("/nonexistent/run"),
        screenshot_dir: PathBuf::from("/nonexistent/shots"),
        hwdec,
        own_config: false,
        video: None,
        in_window: None,
    }
}

impl Services {
    /// Looks for mpv with `looks` from now on, on `store` unless there
    /// is one, and sends the services' events to the queue returned,
    /// which the test hands back with [`take`].
    pub(crate) fn fake_player_looks(
        &mut self,
        store: Store,
        looks: &Arc<Looks>,
    ) -> async_channel::Receiver<Event> {
        let (tx, rx) = async_channel::unbounded();
        self.store.get_or_insert(store);
        self.events = Some(tx);
        self.make_player = looks.make();
        rx
    }

    /// Makes the last look for mpv older than [`RECHECK_GAP`].
    pub(crate) fn age_player_look(&mut self) {
        self.player_checked_at = Instant::now().checked_sub(RECHECK_GAP + Duration::from_secs(1));
    }
}

/// Hands `services` what came on `events` so far, as their listener
/// would, waiting for the answer of the look on its way when `look`.
pub(crate) fn take(
    services: &Entity<Services>,
    events: &async_channel::Receiver<Event>,
    look: bool,
    cx: &mut TestAppContext,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut answered = !look;
    loop {
        cx.run_until_parked();
        match events.try_recv() {
            Ok(event) => {
                answered |= matches!(event, Event::Player(_));
                services.update(cx, |s, cx| s.apply(event, cx));
            }
            Err(_) if answered => break,
            Err(_) => {
                assert!(Instant::now() < deadline, "no answer from the look");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    cx.run_until_parked();
}
