// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback of episodes in the player (M3 plan items 8 and 11; ADR 0024).
//!
//! [`Playback`] opens an episode of the library in the [`Player`] and
//! follows its events: where it stands is saved every
//! [`SAVE_EVERY`], when it pauses, after a seek, and when it ends, so the
//! next play of the same file resumes there; the watched rule, which the
//! player's clock works out, marks the episode watched once. Every write
//! goes through a [`ProgressSink`]: in the app, the tracker update it
//! calls for is queued with it (`sync::record_playback`).
//!
//! - **What mpv sees.** A file of the library, by path, sniffed here as
//!   Matroska, `WebM` or MP4 first ([`domain::media::sniff`]); the title is
//!   the one given (the work and the episode), never a file name. The
//!   subtitle and audio files the scanner found beside it go with it.
//! - **Resume.** A saved position more than [`RESUME_MIN`] in and more
//!   than [`RESUME_TAIL`] before the end is where the next play starts.
//!   The time played before counts toward the watched rule again
//!   ([`Media::played_before`]); the position itself never does.
//! - **Blocking.** Every call reads or writes the database: off the UI
//!   thread.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::episode::{PlaybackPosition, Watched};
use domain::ids::ChapterId;
use domain::library::CompanionRole;
use domain::media::{SNIFF_LEN, sniff};
use domain::playback::EpisodeProgress;
use domain::time::Timestamp;
use player::ipc::MediaTime;
use player::{EndReason, ExternalTrack, LoadId, Location, Media, Player, PlayerEvent, Snapshot};
use storage::Store;

/// How often the position is saved while playing.
pub const SAVE_EVERY: Duration = Duration::from_secs(10);

/// A saved position this close to the start plays from the start.
pub const RESUME_MIN: Duration = Duration::from_secs(5);

/// A saved position this close to the end plays from the start: the
/// credits were left, not the episode.
pub const RESUME_TAIL: Duration = Duration::from_secs(30);

/// A jump of the position by more than this between two states is a
/// seek, saved at once.
const SEEK_JUMP: Duration = Duration::from_secs(15);

/// Where an episode's progress is written.
pub trait ProgressSink: Send + Sync {
    /// Records `progress` of `chapter`, with the tracker update it calls
    /// for. Errors are the sink's to report: playback goes on.
    fn record(&self, chapter: ChapterId, progress: EpisodeProgress);
}

/// Writes straight to the store, with no tracker: for a library with no
/// tracker signed in, and for tests.
pub struct StoreSink(pub Store);

impl ProgressSink for StoreSink {
    fn record(&self, chapter: ChapterId, progress: EpisodeProgress) {
        if let Err(e) = self.0.record_playback(chapter, progress, None) {
            tracing::warn!("cannot record playback of {chapter}: {e}");
        }
    }
}

/// Why an episode cannot be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    /// No such episode, or its library folder is gone from the database.
    NotFound,
    /// The file is not Matroska, `WebM` or MP4, or cannot be read.
    NotPlayable,
    /// The player refused the file or is not there.
    Player,
    /// The database failed.
    Store,
}

impl std::fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "the episode is not in the library",
            Self::NotPlayable => "the file cannot be played",
            Self::Player => "the player refused the file",
            Self::Store => "the library could not be read",
        })
    }
}

impl std::error::Error for PlaybackError {}

impl From<storage::Error> for PlaybackError {
    fn from(e: storage::Error) -> Self {
        tracing::warn!("cannot read the library for playback: {e}");
        Self::Store
    }
}

/// The episode playing, as far as the events tell.
#[derive(Debug, Clone)]
struct Playing {
    load: LoadId,
    chapter: ChapterId,
    position: Option<MediaTime>,
    duration: Option<MediaTime>,
    paused: bool,
    played: Duration,
    watched: Option<Watched>,
    saved_at: Option<Instant>,
}

/// Plays library episodes and keeps their progress.
pub struct Playback {
    player: Arc<dyn Player>,
    store: Store,
    sink: Arc<dyn ProgressSink>,
    now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    playing: Mutex<Option<Playing>>,
}

impl Playback {
    /// Playback through `player`, reading `store` and writing to `sink`;
    /// `now` stamps each write.
    pub fn new(
        player: Arc<dyn Player>,
        store: Store,
        sink: Arc<dyn ProgressSink>,
        now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    ) -> Self {
        Self {
            player,
            store,
            sink,
            now,
            playing: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Playing>> {
        self.playing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The episode playing, if one is.
    #[must_use]
    pub fn playing(&self) -> Option<ChapterId> {
        self.lock().as_ref().map(|p| p.chapter)
    }

    /// Plays `chapter`, an episode of the library, shown as `title`,
    /// from where it was left. What played before is saved first.
    ///
    /// # Errors
    ///
    /// [`PlaybackError::NotFound`] for a chapter that is not an episode
    /// of the library; [`PlaybackError::NotPlayable`] for a file that is
    /// not Matroska, `WebM` or MP4; [`PlaybackError::Player`];
    /// [`PlaybackError::Store`].
    pub fn play_chapter(&self, chapter: ChapterId, title: &str) -> Result<LoadId, PlaybackError> {
        if self.store.episode(chapter)?.is_none() {
            return Err(PlaybackError::NotFound);
        }
        let found = self
            .store
            .chapter(chapter)?
            .ok_or(PlaybackError::NotFound)?;
        let root = self.library_root(found.work)?;
        let path = root.join(&found.file.path);
        let container = sniff_file(&path).ok_or(PlaybackError::NotPlayable)?;
        let location = Location::file(&path).map_err(|_| PlaybackError::NotPlayable)?;
        let mut media =
            Media::new(location, container, title).map_err(|_| PlaybackError::NotPlayable)?;
        if let Some(extras) = self.store.chapter_extras(chapter)? {
            for companion in extras.companions {
                let Ok(location) = Location::file(&root.join(&companion.path)) else {
                    continue;
                };
                let mut track = ExternalTrack::new(location);
                if let Some(lang) = &companion.language {
                    track = track.lang(lang);
                }
                if let Some(label) = &companion.label {
                    track = track.titled(label);
                }
                let added = match companion.role {
                    CompanionRole::Subtitle => media.clone().subtitle(track),
                    CompanionRole::Audio => media.clone().audio(track),
                };
                // Past the player's cap, the rest are left out.
                if let Ok(with) = added {
                    media = with;
                }
            }
        }
        let before = self.store.episode_progress(chapter)?;
        if let Some(p) = before {
            if let Some(at) = p.position.and_then(resume_at)
                && let Some(at) = MediaTime::from_secs(at.as_secs_f64())
            {
                media = media.start_at(at);
            }
            if let Some(ms) = p.played_ms {
                media = media.played_before(Duration::from_millis(u64::from(ms)));
            }
        }
        // What plays now is saved before it is replaced.
        self.save_now();
        let load = self.player.open(media).map_err(|e| {
            tracing::warn!("the player refused an episode: {e}");
            PlaybackError::Player
        })?;
        *self.lock() = Some(Playing {
            load,
            chapter,
            position: None,
            duration: None,
            paused: false,
            played: Duration::ZERO,
            watched: before.and_then(|p| p.watched),
            saved_at: None,
        });
        Ok(load)
    }

    /// The library folder `work` is in.
    fn library_root(&self, work: domain::ids::WorkId) -> Result<PathBuf, PlaybackError> {
        let work = self.store.work(work)?.ok_or(PlaybackError::NotFound)?;
        self.store
            .folders()?
            .into_iter()
            .find(|f| f.id == work.folder)
            .map(|f| f.path)
            .ok_or(PlaybackError::NotFound)
    }

    /// Follows one event of the player.
    pub fn handle(&self, event: &PlayerEvent) {
        self.handle_at(event, Instant::now());
    }

    /// [`Playback::handle`] at `now`, for tests.
    pub fn handle_at(&self, event: &PlayerEvent, now: Instant) {
        match event {
            PlayerEvent::State(snapshot) => self.state(snapshot, now),
            PlayerEvent::Watched { load, progress } => {
                let mut guard = self.lock();
                let Some(p) = guard.as_mut().filter(|p| p.load == *load) else {
                    return;
                };
                p.played = progress.played;
                if p.watched.is_none() {
                    p.watched = Some(Watched { at: (self.now)() });
                }
                let p = p.clone();
                drop(guard);
                self.write(&p, now);
            }
            PlayerEvent::Ended {
                load,
                reason,
                progress,
            } => {
                let ended = {
                    let mut guard = self.lock();
                    if guard.as_ref().is_some_and(|p| p.load == *load) {
                        guard.take()
                    } else {
                        None
                    }
                };
                if let Some(mut p) = ended {
                    p.played = p.played.max(progress.played);
                    if progress.watched && p.watched.is_none() {
                        p.watched = Some(Watched { at: (self.now)() });
                    }
                    // A file mpv never played has nothing to save.
                    if !matches!(reason, EndReason::Refused(_) | EndReason::Unavailable) {
                        self.write(&p, now);
                    }
                }
            }
            PlayerEvent::Exited { .. } => {
                let gone = self.lock().take();
                if let Some(p) = gone {
                    self.write(&p, now);
                }
            }
            _ => {}
        }
    }

    fn state(&self, snapshot: &Snapshot, now: Instant) {
        let mut guard = self.lock();
        let Some(p) = guard.as_mut().filter(|p| Some(p.load) == snapshot.load) else {
            return;
        };
        let jumped = match (p.position, snapshot.position) {
            (Some(a), Some(b)) => (a.as_secs() - b.as_secs()).abs() > SEEK_JUMP.as_secs_f64(),
            _ => false,
        };
        let paused_now = snapshot.paused && !p.paused;
        p.position = snapshot.position.or(p.position);
        p.duration = snapshot.duration.or(p.duration);
        p.paused = snapshot.paused;
        p.played = p.played.max(snapshot.progress.played);
        let due = p
            .saved_at
            .is_none_or(|at| now.duration_since(at) >= SAVE_EVERY);
        if p.position.is_some() && p.duration.is_some() && (due || jumped || paused_now) {
            let p = p.clone();
            drop(guard);
            self.write(&p, now);
        }
    }

    /// Saves what plays now, if anything, as it stands.
    fn save_now(&self) {
        let p = self.lock().clone();
        if let Some(p) = p {
            self.write(&p, Instant::now());
        }
    }

    fn write(&self, p: &Playing, now: Instant) {
        let position = match (p.position, p.duration) {
            (Some(at), Some(of)) => PlaybackPosition::from_secs(at.as_secs(), of.as_secs()).ok(),
            _ => None,
        };
        let progress = EpisodeProgress {
            position,
            played_ms: position.map(|_| u32::try_from(p.played.as_millis()).unwrap_or(u32::MAX)),
            watched: p.watched,
            updated_at: (self.now)(),
        }
        .clamped();
        if progress.position.is_none() && progress.watched.is_none() {
            return;
        }
        self.sink.record(p.chapter, progress);
        if let Some(current) = self.lock().as_mut().filter(|c| c.load == p.load) {
            current.saved_at = Some(now);
        }
    }
}

/// Where a saved position resumes, if it does.
fn resume_at(position: PlaybackPosition) -> Option<Duration> {
    let at = position.position();
    let left = position.duration().saturating_sub(at);
    (at > RESUME_MIN && left > RESUME_TAIL).then_some(at)
}

/// The container of the file at `path`, from its first bytes.
fn sniff_file(path: &Path) -> Option<domain::media::Container> {
    let mut head = Vec::with_capacity(SNIFF_LEN);
    File::open(path)
        .ok()?
        .take(SNIFF_LEN as u64)
        .read_to_end(&mut head)
        .ok()?;
    sniff(&head)
}

#[cfg(test)]
mod tests;
