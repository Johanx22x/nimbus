// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Looking for mpv and making playback on it, again when it matters.
//!
//! The first look runs at start ([`Services::start_playback`]). One that
//! found no usable mpv is not the last word: mpv may be installed while
//! Nimbus runs, or `mpv --version` may have run out of time on a busy
//! machine. So a Play, Settings → Player shown, or its "Check again"
//! look again ([`Services::recheck_player`]); a Play that started a
//! look goes ahead once mpv is found ([`WaitingPlay`]). Only one look
//! runs at a time, off the UI thread, and those nobody asked for keep
//! [`RECHECK_GAP`] apart.
//!
//! A new mpv path, hardware decoding, "Use my mpv configuration" or
//! screenshot folder makes the player again from the new settings: at
//! once when nothing plays, else at the first Play asked for once
//! nothing does. Every look goes through [`MpvBinary::find_in`], with
//! all its checks.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{App, Context};
use player::process::{MpvBinary, Version};
use storage::Store;

use super::{Counted, PlayerSetup, PlayerState, Services, playback, worker::Event};

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;

/// The least time between two looks for mpv the user did not ask for:
/// a Play or the settings page shown again and again start one look,
/// not one each.
pub(crate) const RECHECK_GAP: Duration = Duration::from_secs(5);

/// The player a look found.
pub(crate) struct MadePlayer {
    /// mpv's release.
    pub version: Version,
    /// mpv's absolute, canonical path.
    pub path: PathBuf,
    /// The player on it.
    pub player: Arc<dyn player::Player>,
}

/// What a look for the player found: the file it took, if any, and the
/// player or why there is none. Blocking.
pub(crate) type MakePlayer =
    dyn Fn(&PlayerSetup) -> (Option<PathBuf>, Result<MadePlayer, PlayerState>) + Send + Sync;

/// The real look: the mpv `setup` names, or the first on this process's
/// `PATH`, checked as [`MpvBinary::find_in`] does, and an
/// [`player::MpvPlayer`] on it. It starts `mpv --version`.
pub(crate) fn make_mpv(setup: &PlayerSetup) -> (Option<PathBuf>, Result<MadePlayer, PlayerState>) {
    let search = std::env::var_os("PATH");
    let configured = setup.mpv.as_deref();
    let candidate = MpvBinary::candidate(configured, search.as_deref()).ok();
    let binary = match MpvBinary::find_in(configured, search.as_deref()) {
        Ok(binary) => binary,
        Err(e) => {
            tracing::info!("no usable mpv: {e}");
            return (candidate, Err(PlayerState::Missing(e)));
        }
    };
    // Checked at each look, so a sandbox made possible since (bubblewrap
    // installed) is found by "Check again". None on Windows (ADR 0040).
    #[cfg(unix)]
    if let Err(e) = player::process::sandbox::mechanism(player::process::Sandbox::Auto) {
        tracing::warn!("mpv cannot be sandboxed: {e}");
        return (candidate, Err(PlayerState::NoSandbox(e)));
    }
    let version = binary.version();
    let path = binary.path().to_path_buf();
    let options = player::process::LaunchOptions::new(&setup.runtime_dir, &setup.screenshot_dir)
        .hardware_decoding(setup.hwdec)
        .own_config(setup.own_config);
    #[cfg(target_os = "linux")]
    let made: std::io::Result<Arc<dyn player::Player>> = match in_window(setup) {
        Some(in_window) => in_window
            .player(
                &setup.runtime_dir,
                setup.hwdec,
                true,
                Some((binary, options)),
            )
            .map(|p| Arc::new(p) as Arc<dyn player::Player>),
        None => player::MpvPlayer::new(binary, options).map(|p| Arc::new(p) as _),
    };
    // Elsewhere video plays in mpv's own window only.
    #[cfg(not(target_os = "linux"))]
    let made: std::io::Result<Arc<dyn player::Player>> =
        player::MpvPlayer::new(binary, options).map(|p| Arc::new(p) as _);
    match made {
        Ok(player) => (
            candidate,
            Ok(MadePlayer {
                version,
                path,
                player,
            }),
        ),
        Err(e) => {
            tracing::error!("cannot start the player: {e}");
            (candidate, Err(PlayerState::Failed))
        }
    }
}

/// What video in the window needs, when `setup` plays there: chosen,
/// or not chosen and available.
#[cfg(target_os = "linux")]
fn in_window(setup: &PlayerSetup) -> Option<&crate::in_window::InWindow> {
    use crate::settings::player::VideoPlace;
    match setup.video {
        Some(VideoPlace::Separate) => None,
        Some(VideoPlace::InWindow) | None => setup.in_window.as_ref(),
    }
}

/// Looks for the player as `setup` says and makes playback ready on it,
/// following its events into `events`. Blocking.
fn ready_player(
    setup: &PlayerSetup,
    look: &MakePlayer,
    store: Store,
    sink: Counted,
    events: &async_channel::Sender<Event>,
) -> (Option<PathBuf>, PlayerState) {
    let (candidate, found) = look(setup);
    let made = match found {
        Ok(found) => found,
        Err(state) => return (candidate, state),
    };
    let playback = Arc::new(playback::Playback::new(
        made.player,
        store,
        Arc::new(sink),
        Arc::new(|| domain::time::Timestamp::from_system_time(std::time::SystemTime::now())),
    ));
    let report = events.clone();
    if let Err(e) = playback.follow(move |now| {
        let _ = report.send_blocking(Event::NowPlaying(Arc::new(now)));
    }) {
        tracing::error!("cannot follow the player: {e}");
        playback.let_go();
        return (candidate, PlayerState::Failed);
    }
    (
        candidate,
        PlayerState::Ready {
            version: made.version,
            path: made.path,
            playback,
        },
    )
}

/// One of the services' own plays, on the playback it is given.
pub(crate) type PlayFn =
    dyn FnOnce(&playback::Playback) -> Result<(), playback::PlaybackError> + Send;

/// A screen's play, told whether the player is ready.
pub(crate) type TellFn = dyn FnOnce(bool, &mut App);

/// A play asked for while mpv is looked for: it goes ahead once mpv is
/// found, and says mpv is needed if it is not.
pub(crate) enum WaitingPlay {
    /// One of the services' own plays.
    Play(Box<PlayFn>),
    /// A screen's.
    Screen(Box<TellFn>),
}

/// Who asks for a new look for mpv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    /// Play, or the settings page shown: not within 5 s of the last
    /// look.
    Auto,
    /// The user's "Check again": whenever no look runs.
    Asked,
}

impl Services {
    /// Looks for mpv off the UI thread as `setup` says and, when it is
    /// there, makes playback ready on it: mpv itself starts when an
    /// episode is first played. Its state arrives as [`Event::Player`],
    /// what plays as [`Event::NowPlaying`]. Called again with other
    /// settings, it makes the player again from them, at once when
    /// nothing plays, else at the first Play once nothing does. Does
    /// nothing without a library database, or with the same settings.
    /// Returns whether a look started.
    pub fn start_playback(&mut self, setup: PlayerSetup) -> bool {
        if self.player_setup.as_ref() == Some(&setup) {
            return false;
        }
        self.player_setup = Some(setup);
        match self.player_state {
            PlayerState::NotStarted => self.look_for_player(),
            // Its answer is for the settings before: taken, it looks
            // again ([`Services::take_player`]).
            PlayerState::Checking => false,
            PlayerState::Ready { .. }
            | PlayerState::Missing(_)
            | PlayerState::Failed
            | PlayerState::NoSandbox(_) => self.player_idle() && self.make_player_again(),
        }
    }

    /// Looks for mpv again when none could be used, as `why` allows.
    /// Returns whether a look runs now, this one or one already on its
    /// way.
    pub fn recheck_player(&mut self, why: Recheck, cx: &mut Context<Self>) -> bool {
        let looking = self.recheck(why);
        if looking {
            cx.notify();
        }
        looking
    }

    /// For a screen's Play with no player ready: looks for mpv again and
    /// `tell`s whether it was found once the look ends. Returns false,
    /// telling nothing, when no look runs: the screen says mpv is needed
    /// itself.
    pub fn check_player_for_play(
        &mut self,
        tell: impl FnOnce(bool, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.recheck_player(Recheck::Auto, cx) {
            return false;
        }
        self.waiting_play = Some(WaitingPlay::Screen(Box::new(tell)));
        true
    }

    /// The file the last look for mpv took, found or refused.
    #[must_use]
    pub fn mpv_candidate(&self) -> Option<&std::path::Path> {
        self.mpv_candidate.as_deref()
    }

    /// As [`Services::recheck_player`], for a caller that notifies.
    fn recheck(&mut self, why: Recheck) -> bool {
        match self.player_state {
            PlayerState::Checking => return true,
            PlayerState::Missing(_) | PlayerState::Failed | PlayerState::NoSandbox(_) => {}
            PlayerState::NotStarted | PlayerState::Ready { .. } => return false,
        }
        let recent = self
            .player_checked_at
            .is_some_and(|at| at.elapsed() < RECHECK_GAP);
        if why == Recheck::Auto && recent {
            return false;
        }
        self.look_for_player()
    }

    /// Whether a Play waits for a look for mpv: one on its way, one it
    /// starts, or the player made again from changed settings now that
    /// nothing plays.
    pub(super) fn wait_for_player(&mut self) -> bool {
        // A look on its way is waited for first: one made from settings
        // since changed is redone as it is taken ([`Services::take_player`]),
        // and a second look now would run beside it.
        if matches!(self.player_state, PlayerState::Checking) {
            return true;
        }
        if self.player_stale() && self.player_idle() {
            return self.make_player_again();
        }
        match self.player_state {
            PlayerState::Checking => true,
            PlayerState::Missing(_) | PlayerState::Failed | PlayerState::NoSandbox(_) => {
                self.recheck(Recheck::Auto)
            }
            PlayerState::NotStarted | PlayerState::Ready { .. } => false,
        }
    }

    /// Play found no mpv to start: the root opens the "mpv needed"
    /// dialog.
    pub(super) fn no_player(&mut self) {
        self.play_failed = Some(Arc::new(playback::PlaybackError::Player));
        self.mpv_needed += 1;
        // Through the worker's queue, so whoever observes hears it.
        if let Some(events) = &self.events {
            let _ = events.try_send(Event::MpvNeeded);
        }
    }

    /// Whether the settings changed since the player was made.
    fn player_stale(&self) -> bool {
        self.player_made.is_some() && self.player_made != self.player_setup
    }

    /// Whether nothing plays or is on its way to the player: a play
    /// still reading the library or starting its stream counts, before
    /// the playback knows of it.
    fn player_idle(&self) -> bool {
        self.plays_in_flight.load(Ordering::Acquire) == 0
            && self
                .playback
                .as_ref()
                .is_none_or(|p| p.playing().is_none() && p.loading().is_none())
    }

    /// Lets the player go and looks for one from the settings now.
    fn make_player_again(&mut self) -> bool {
        if let Some(old) = self.playback.take() {
            old.let_go();
        }
        self.player_quit = None;
        self.look_for_player()
    }

    /// Starts a look for mpv on its own thread, from the settings now.
    /// Returns whether it started; without a library database or
    /// settings nothing does.
    fn look_for_player(&mut self) -> bool {
        let (Some(setup), Some(store), Some(events)) = (
            self.player_setup.clone(),
            self.store.clone(),
            self.events.clone(),
        ) else {
            return false;
        };
        let sink = Counted {
            sink: playback::SyncSink {
                store: store.clone(),
                key: self.tracker_key.clone(),
                signed: self.signed.clone(),
                image_hosts: tracker::DEFAULT_IMAGE_HOSTS,
                sync: self.sync.clone(),
            },
            saves: Arc::clone(&self.progress_saves),
        };
        let make = Arc::clone(&self.make_player);
        self.player_made = Some(setup.clone());
        let spawned = std::thread::Builder::new()
            .name("player-start".into())
            .spawn(move || {
                let (candidate, state) = ready_player(&setup, &*make, store, sink, &events);
                let _ = events.send_blocking(Event::MpvCandidate(candidate));
                let _ = events.send_blocking(Event::Player(state));
            });
        if let Err(e) = spawned {
            tracing::error!("cannot look for the player: {e}");
            self.player_state = PlayerState::Failed;
            return false;
        }
        self.player_state = PlayerState::Checking;
        true
    }

    /// A look for mpv ended with `state`. One made from settings that
    /// changed meanwhile is let go and the look runs again; otherwise a
    /// play that waited for it goes ahead, or says mpv is needed.
    pub(super) fn take_player(&mut self, state: PlayerState, cx: &mut Context<Self>) {
        self.player_checked_at = Some(Instant::now());
        if self.player_stale() {
            if let PlayerState::Ready { playback, .. } = &state {
                playback.let_go();
            }
            if self.look_for_player() {
                return;
            }
        } else {
            if let PlayerState::Ready { playback, .. } = &state {
                self.attach_playback(Arc::clone(playback), cx);
            }
            self.player_state = state;
        }
        let Some(waiting) = self.waiting_play.take() else {
            return;
        };
        let playback = self.playback.clone();
        match waiting {
            WaitingPlay::Play(f) => match playback {
                Some(playback) => self.spawn_play(&playback, f, cx),
                None => self.no_player(),
            },
            WaitingPlay::Screen(tell) => {
                let ready = playback.is_some();
                cx.defer(move |cx| tell(ready, cx));
            }
        }
    }

    /// Playback found its player: streams come from the download
    /// service, and the player quits with the app.
    fn attach_playback(&mut self, playback: Arc<playback::Playback>, cx: &mut Context<Self>) {
        // Never two: one left behind would keep its player, and an mpv
        // nobody quits.
        if let Some(old) = self.playback.take()
            && !Arc::ptr_eq(&old, &playback)
        {
            old.let_go();
        }
        if let Some(service) = &self.download_service {
            playback.set_streams(Arc::clone(service) as Arc<dyn playback::Streams>);
        }
        playback.set_settings(self.play_settings.clone());
        self.player_quit = Some(cx.on_app_quit({
            let playback = Arc::clone(&playback);
            move |_, cx| {
                // What plays is saved as mpv reports its end, which may
                // take longer than GPUI waits: the app waits for it once
                // the event loop is over.
                match cx.try_global::<super::quit::QuitWork>() {
                    Some(work) => playback.quit_saving(work.begin("the player")),
                    None => playback.quit(),
                }
                async {}
            }
        }));
        self.playback = Some(playback);
    }
}
