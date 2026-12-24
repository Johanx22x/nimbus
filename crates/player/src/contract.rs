// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The player contract the app uses: what can be opened, the controls,
//! the observed state and the events.
//!
//! Every method of [`Player`] returns at once: it checks its arguments
//! and queues the work. Whatever then happens in the player (a file that
//! loads or fails, a control mpv refuses, the process going away) comes
//! back as a [`PlayerEvent`] on the channel from [`Player::events`],
//! which an async task on any executor can read. So no caller thread
//! ever waits on mpv, and the UI thread may call any method.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use domain::episode::WatchedThreshold;
use domain::media::Container;

use crate::clock::WatchProgress;
use crate::ipc::{
    ChapterList, Command, EncodeError, MediaTime, MediaTitle, MpvError, ScreenshotKind,
    SeekPrecision, SeekTarget, Setting, Step, Target, TargetError, TrackList, TrackSelection,
};

/// The most external subtitle or audio tracks one load may add, each.
pub const MAX_EXTERNAL_TRACKS: usize = 32;

/// The window scale of the small window.
pub(crate) const SMALL_WINDOW_SCALE: f64 = 0.5;

/// One load of one file, as [`Player::open`] returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LoadId(pub(crate) u64);

impl LoadId {
    /// The id as a number, increasing with each open.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Where a file or a track is: a local path, checked to be a regular
/// file when it is opened (off the caller's thread), or a loopback URL
/// from the stream server. `Debug` never shows either.
#[derive(Clone, PartialEq, Eq)]
pub enum Location {
    /// An absolute local path.
    File(PathBuf),
    /// An `http://` URL on the loopback interface.
    Loopback(Target),
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(_) => f.write_str("Location::File(..)"),
            Self::Loopback(_) => f.write_str("Location::Loopback(..)"),
        }
    }
}

impl Location {
    /// A local file. Only the path is checked here; that it names a
    /// regular file is checked when it is opened.
    ///
    /// # Errors
    ///
    /// When the path is relative, not UTF-8, too long or holds a control
    /// character.
    pub fn file(path: &Path) -> Result<Self, TargetError> {
        Target::file_path(path)?;
        Ok(Self::File(path.to_path_buf()))
    }

    /// A loopback URL.
    ///
    /// # Errors
    ///
    /// As [`Target::loopback`].
    pub fn loopback(url: &str) -> Result<Self, TargetError> {
        Target::loopback(url).map(Self::Loopback)
    }
}

/// Why a [`Media`] could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MediaError {
    /// The title has nothing visible after cleaning.
    #[error("the title is empty")]
    EmptyTitle,
    /// A path or URL failed its checks.
    #[error(transparent)]
    Location(#[from] TargetError),
    /// Over [`MAX_EXTERNAL_TRACKS`] subtitle or audio tracks.
    #[error("too many external tracks")]
    TooManyTracks,
}

/// A subtitle or audio track in a file of its own, added after the main
/// file loads. `Debug` shows no path, title or language.
#[derive(Clone, PartialEq, Eq)]
pub struct ExternalTrack {
    pub(crate) location: Location,
    pub(crate) title: Option<String>,
    pub(crate) lang: Option<String>,
    pub(crate) select: bool,
}

impl fmt::Debug for ExternalTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalTrack")
            .field("location", &self.location)
            .field("select", &self.select)
            .finish_non_exhaustive()
    }
}

impl ExternalTrack {
    /// A track at `location`, left to mpv's choice.
    #[must_use]
    pub fn new(location: Location) -> Self {
        Self {
            location,
            title: None,
            lang: None,
            select: false,
        }
    }

    /// The title shown in the track menu; cleaned when sent.
    #[must_use]
    pub fn titled(mut self, title: &str) -> Self {
        self.title = Some(title.to_owned());
        self
    }

    /// The language tag; cleaned when sent.
    #[must_use]
    pub fn lang(mut self, lang: &str) -> Self {
        self.lang = Some(lang.to_owned());
        self
    }

    /// Selects the track once added.
    #[must_use]
    pub fn selected(mut self, select: bool) -> Self {
        self.select = select;
        self
    }
}

/// What [`Player::open`] plays: a file or a stream, with the title mpv
/// shows, and the options for this load alone. `Debug` shows no path,
/// URL or title.
#[derive(Clone)]
pub struct Media {
    pub(crate) location: Location,
    pub(crate) container: Container,
    pub(crate) title: MediaTitle,
    pub(crate) start: Option<MediaTime>,
    pub(crate) subtitles: Vec<ExternalTrack>,
    pub(crate) audio: Vec<ExternalTrack>,
    pub(crate) fonts_dir: Option<PathBuf>,
    pub(crate) keyframe_seeks: bool,
    pub(crate) threshold: WatchedThreshold,
    pub(crate) credit: Duration,
}

impl fmt::Debug for Media {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Media")
            .field("location", &self.location)
            .field("container", &self.container)
            .field("title", &self.title)
            .field("start", &self.start)
            .field("subtitles", &self.subtitles.len())
            .field("audio", &self.audio.len())
            .field("fonts_dir", &self.fonts_dir.is_some())
            .field("keyframe_seeks", &self.keyframe_seeks)
            .field("threshold", &self.threshold)
            .finish_non_exhaustive()
    }
}

impl Media {
    /// A file or stream whose container was sniffed as `container`,
    /// shown as `title` (the tracker title and the episode, never a URL
    /// or a torrent name). mpv is held to that container's demuxer.
    ///
    /// # Errors
    ///
    /// [`MediaError::EmptyTitle`] when the title has nothing visible.
    pub fn new(location: Location, container: Container, title: &str) -> Result<Self, MediaError> {
        Ok(Self {
            location,
            container,
            title: MediaTitle::new(title).ok_or(MediaError::EmptyTitle)?,
            start: None,
            subtitles: Vec::new(),
            audio: Vec::new(),
            fonts_dir: None,
            keyframe_seeks: false,
            threshold: WatchedThreshold::DEFAULT,
            credit: Duration::ZERO,
        })
    }

    /// Starts playback at `at` (a resume).
    #[must_use]
    pub fn start_at(mut self, at: MediaTime) -> Self {
        self.start = Some(at);
        self
    }

    /// Adds an external subtitle track.
    ///
    /// # Errors
    ///
    /// [`MediaError::TooManyTracks`] past [`MAX_EXTERNAL_TRACKS`].
    pub fn subtitle(mut self, track: ExternalTrack) -> Result<Self, MediaError> {
        if self.subtitles.len() >= MAX_EXTERNAL_TRACKS {
            return Err(MediaError::TooManyTracks);
        }
        self.subtitles.push(track);
        Ok(self)
    }

    /// Adds an external audio track.
    ///
    /// # Errors
    ///
    /// [`MediaError::TooManyTracks`] past [`MAX_EXTERNAL_TRACKS`].
    pub fn audio(mut self, track: ExternalTrack) -> Result<Self, MediaError> {
        if self.audio.len() >= MAX_EXTERNAL_TRACKS {
            return Err(MediaError::TooManyTracks);
        }
        self.audio.push(track);
        Ok(self)
    }

    /// Fonts for ASS subtitles, for this file only. Checked to be a
    /// folder when it is opened.
    ///
    /// # Errors
    ///
    /// When the path is relative, not UTF-8, too long or holds a control
    /// character.
    pub fn fonts_dir(mut self, dir: &Path) -> Result<Self, MediaError> {
        Target::file_path(dir)?;
        self.fonts_dir = Some(dir.to_path_buf());
        Ok(self)
    }

    /// Seeks go to keyframes (`hr-seek=no`), as while a stream is still
    /// incomplete; otherwise mpv's default. Changed during playback with
    /// [`Control::KeyframeSeeks`].
    #[must_use]
    pub fn keyframe_seeks(mut self, on: bool) -> Self {
        self.keyframe_seeks = on;
        self
    }

    /// The share of the duration that counts as watched.
    #[must_use]
    pub fn watched_threshold(mut self, threshold: WatchedThreshold) -> Self {
        self.threshold = threshold;
        self
    }

    /// Played time this file had in earlier sessions
    /// ([`WatchProgress::played`] as Nimbus saved it), so a resumed
    /// episode still reaches the watched rule. Never a saved position.
    #[must_use]
    pub fn played_before(mut self, played: Duration) -> Self {
        self.credit = played;
        self
    }

    /// The cleaned title.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_str()
    }

    /// Where it is.
    #[must_use]
    pub fn location(&self) -> &Location {
        &self.location
    }

    /// The container it was sniffed as.
    #[must_use]
    pub fn container(&self) -> Container {
        self.container
    }

    /// Where playback starts, if not at the beginning.
    #[must_use]
    pub fn start(&self) -> Option<MediaTime> {
        self.start
    }
}

/// Where a seek goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTo {
    /// To this time.
    Absolute(MediaTime),
    /// This many seconds forward, or back when negative.
    Relative(f64),
}

/// A control the user works. Seeks and chapter steps made through these
/// count as the user's own for the watched rule.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Control {
    /// Unpause.
    Play,
    /// Pause.
    Pause,
    /// Pause or unpause.
    TogglePause,
    /// Seek.
    Seek {
        /// Where to.
        to: SeekTo,
        /// To a keyframe or the exact frame, or as `hr-seek` says.
        precision: SeekPrecision,
    },
    /// Playback speed, 0.25 to 4, pitch corrected.
    Speed(f64),
    /// Volume, 0 to 130.
    Volume(f64),
    /// Mute.
    Mute(bool),
    /// The audio track.
    AudioTrack(TrackSelection),
    /// The subtitle track; followed by a refresh seek, so the new track
    /// shows at once.
    SubtitleTrack(TrackSelection),
    /// Show or hide the subtitles.
    SubtitleVisible(bool),
    /// Subtitle delay in seconds, -600 to 600.
    SubtitleDelay(f64),
    /// The next or previous chapter.
    Chapter(Step),
    /// One frame forward or back, then paused.
    FrameStep(Step),
    /// A screenshot into the screenshot folder.
    Screenshot(ScreenshotKind),
    /// The small window (half the video's size) or the normal one.
    SmallWindow(bool),
    /// Keyframe seeks (`hr-seek=no`) or mpv's default: switched off when
    /// a stream completes.
    KeyframeSeeks(bool),
}

impl Control {
    /// A name safe to log.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::TogglePause => "toggle-pause",
            Self::Seek { .. } => "seek",
            Self::Speed(_) => "speed",
            Self::Volume(_) => "volume",
            Self::Mute(_) => "mute",
            Self::AudioTrack(_) => "audio-track",
            Self::SubtitleTrack(_) => "subtitle-track",
            Self::SubtitleVisible(_) => "subtitle-visible",
            Self::SubtitleDelay(_) => "subtitle-delay",
            Self::Chapter(_) => "chapter",
            Self::FrameStep(_) => "frame-step",
            Self::Screenshot(_) => "screenshot",
            Self::SmallWindow(_) => "small-window",
            Self::KeyframeSeeks(_) => "keyframe-seeks",
        }
    }

    /// Whether it needs a loaded file: the rest are kept and applied to
    /// the next mpv too.
    #[must_use]
    pub fn needs_file(&self) -> bool {
        !matches!(self, Self::Speed(_) | Self::Volume(_) | Self::Mute(_))
    }

    /// The mpv command it becomes. A seek is checked in its relative
    /// form; the worker turns it into the command it sends.
    pub(crate) fn command(&self) -> Command {
        match *self {
            Self::Play => Command::Set(Setting::Pause(false)),
            Self::Pause => Command::Set(Setting::Pause(true)),
            Self::TogglePause => Command::Cycle {
                property: crate::ipc::Cyclable::Pause,
                direction: crate::ipc::Direction::Up,
            },
            Self::Seek { to, precision } => Command::Seek {
                to: match to {
                    SeekTo::Absolute(t) => SeekTarget::Absolute(t),
                    SeekTo::Relative(s) => SeekTarget::Relative(s),
                },
                precision,
            },
            Self::Speed(s) => Command::Set(Setting::Speed(s)),
            Self::Volume(v) => Command::Set(Setting::Volume(v)),
            Self::Mute(m) => Command::Set(Setting::Mute(m)),
            Self::AudioTrack(t) => Command::Set(Setting::Aid(t)),
            Self::SubtitleTrack(t) => Command::Set(Setting::Sid(t)),
            Self::SubtitleVisible(v) => Command::Set(Setting::SubVisibility(v)),
            Self::SubtitleDelay(d) => Command::Set(Setting::SubDelay(d)),
            Self::Chapter(step) => Command::ChapterStep(step),
            Self::FrameStep(step) => Command::FrameStep(step),
            Self::Screenshot(kind) => Command::Screenshot(kind),
            Self::SmallWindow(on) => Command::Set(Setting::WindowScale(if on {
                SMALL_WINDOW_SCALE
            } else {
                1.0
            })),
            Self::KeyframeSeeks(on) => Command::Set(Setting::HrSeek(if on {
                crate::ipc::HrSeek::No
            } else {
                crate::ipc::HrSeek::Default
            })),
        }
    }

    /// Checks the arguments' ranges, without sending anything.
    ///
    /// # Errors
    ///
    /// [`PlayerError::Invalid`] for a number out of range.
    pub fn check(&self) -> Result<(), PlayerError> {
        self.command()
            .args()
            .map(|_| ())
            .map_err(PlayerError::Invalid)
    }
}

/// Why a [`Player`] call was not queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PlayerError {
    /// Too much work is queued already.
    #[error("the player is busy")]
    Busy,
    /// The player was shut down.
    #[error("the player is shut down")]
    Closed,
    /// An argument is out of range.
    #[error(transparent)]
    Invalid(EncodeError),
}

/// Why a control or a track did not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Failure {
    /// No file is loaded.
    NotLoaded,
    /// mpv refused it.
    Refused(MpvError),
    /// A path failed its checks (an external track).
    BadLocation(TargetError),
    /// mpv did not answer in time.
    Timeout,
    /// mpv went away first.
    Gone,
}

/// Why a load ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndReason {
    /// [`Player::stop`].
    Stopped,
    /// Another file was opened.
    Replaced,
    /// [`Player::quit`].
    Quit,
    /// mpv went away: its window was closed, or it crashed.
    Exited,
    /// mpv could not load or play the file.
    Failed,
    /// The file, URL or fonts folder failed its checks; mpv never saw it.
    Refused(TargetError),
    /// mpv could not be started.
    Unavailable,
}

/// What the player shows now, coalesced: published at most four times a
/// second. Text in it (track and chapter titles, languages) is cleaned
/// and capped by [`crate::ipc`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mpv's own state flags, one each"
)]
pub struct Snapshot {
    /// The current load, until it ends.
    pub load: Option<LoadId>,
    /// The title mpv shows (`media-title`), cleaned.
    pub title: Option<String>,
    /// mpv is running.
    pub running: bool,
    /// The file has loaded and not ended.
    pub loaded: bool,
    /// No file is loaded in mpv.
    pub idle: bool,
    /// The position.
    pub position: Option<MediaTime>,
    /// The duration, as the file claims it.
    pub duration: Option<MediaTime>,
    /// Paused.
    pub paused: bool,
    /// Waiting for data (`paused-for-cache`).
    pub buffering: bool,
    /// A seek is under way.
    pub seeking: bool,
    /// Playback is at the end of the file (mpv holds the last frame).
    pub eof: bool,
    /// The speed.
    pub speed: f64,
    /// The volume, 0 to 130.
    pub volume: f64,
    /// Muted.
    pub muted: bool,
    /// The tracks, cleaned.
    pub tracks: TrackList,
    /// The chapters, cleaned.
    pub chapters: ChapterList,
    /// The current chapter.
    pub chapter: Option<u16>,
    /// What the watch clock counted for this load.
    pub progress: WatchProgress,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            load: None,
            title: None,
            running: false,
            loaded: false,
            idle: true,
            position: None,
            duration: None,
            paused: false,
            buffering: false,
            seeking: false,
            eof: false,
            speed: 1.0,
            volume: 100.0,
            muted: false,
            tracks: TrackList::default(),
            chapters: ChapterList::default(),
            chapter: None,
            progress: WatchProgress::default(),
        }
    }
}

impl Snapshot {
    /// Clears what belongs to one load, keeping the process state, the
    /// volume, mute and speed, and pause.
    ///
    /// `pause` is mpv's, not the file's: `keep-open` sets it at the end
    /// of a file, and it stays set through the next `loadfile`. mpv
    /// reports a property only when it changes, so a snapshot that
    /// cleared it here would show a paused mpv as playing until the
    /// user pressed the button. The worker unpauses mpv for each new
    /// load instead, and the change comes back as any other.
    pub(crate) fn new_load(&mut self, load: Option<LoadId>) {
        *self = Self {
            load,
            running: self.running,
            idle: self.idle,
            paused: self.paused,
            speed: self.speed,
            volume: self.volume,
            muted: self.muted,
            ..Self::default()
        };
    }

    /// Whether playback advances now.
    pub(crate) fn playing(&self) -> bool {
        self.loaded && !self.paused && !self.buffering && !self.seeking && !self.eof
    }
}

/// What happened in the player.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum PlayerEvent {
    /// The state changed: at most four a second, and always right before
    /// [`PlayerEvent::Ended`] and [`PlayerEvent::Exited`].
    State(Box<Snapshot>),
    /// The file loaded; its tracks follow in the state.
    FileLoaded {
        /// The load.
        load: LoadId,
    },
    /// Playback started after the load or a seek.
    PlaybackRestart {
        /// The load.
        load: LoadId,
    },
    /// Playback reached the end of the file. mpv keeps the last frame,
    /// so the load has not ended; a seek back plays on, and this may come
    /// again.
    EndReached {
        /// The load.
        load: LoadId,
    },
    /// The watched rule held for the first time in this load.
    Watched {
        /// The load.
        load: LoadId,
        /// The counts when it did.
        progress: WatchProgress,
    },
    /// The load ended: once per load.
    Ended {
        /// The load.
        load: LoadId,
        /// Why.
        reason: EndReason,
        /// The final counts.
        progress: WatchProgress,
    },
    /// A control, or an external track, did not take.
    Failed {
        /// The load it was for, if any.
        load: Option<LoadId>,
        /// What it was, safe to log.
        what: &'static str,
        /// Why.
        failure: Failure,
    },
    /// Where the picture goes, from a [`crate::HelperPlayer`] only: once
    /// for each helper that sends its first frame, or for each window
    /// player started in its place.
    Output(VideoOutput),
    /// The decoder of this load, once playback first starts (from a
    /// [`crate::HelperPlayer`] only): `hwdec-current`. A missing GPU
    /// grant shows up as nothing but this (S5c finding 5).
    Decoder {
        /// The load.
        load: LoadId,
        /// The hardware decoder in use (`nvdec`, `vaapi`), or `None` for
        /// software decoding.
        hwdec: Option<String>,
    },
    /// The helper's frame session ended before the helper did (from a
    /// [`crate::HelperPlayer`] only): no more frames come from it.
    FramesEnded {
        /// Why.
        reason: crate::SessionEnd,
    },
    /// The mpv process ended. The next open starts a new one.
    Exited {
        /// Nimbus asked for it ([`Player::quit`]).
        requested: bool,
        /// It had to be killed.
        killed: bool,
        /// The signal that ended it, if one did.
        signal: Option<i32>,
    },
}

/// Where a [`crate::HelperPlayer`]'s picture goes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VideoOutput {
    /// The helper renders on this GPU, in this format: what its first
    /// accepted frame was.
    Helper {
        /// The render node Nimbus granted it.
        render_node: PathBuf,
        /// The DRM fourcc.
        fourcc: u32,
        /// The DRM modifier.
        modifier: u64,
    },
    /// mpv's own window, because the helper could not be started.
    Window,
}

/// A video player. Every method returns at once (see the module docs);
/// results come as [`PlayerEvent`]s.
pub trait Player: Send + Sync {
    /// Plays `media`, replacing what plays. The returned id names the
    /// load in later events.
    ///
    /// # Errors
    ///
    /// [`PlayerError::Busy`] or [`PlayerError::Closed`].
    fn open(&self, media: Media) -> Result<LoadId, PlayerError>;

    /// Works a control.
    ///
    /// # Errors
    ///
    /// [`PlayerError::Invalid`] for an argument out of range, and
    /// [`PlayerError::Busy`] or [`PlayerError::Closed`].
    fn control(&self, control: Control) -> Result<(), PlayerError>;

    /// Unloads the file; mpv stays, idle, for the next one.
    ///
    /// # Errors
    ///
    /// [`PlayerError::Busy`] or [`PlayerError::Closed`].
    fn stop(&self) -> Result<(), PlayerError>;

    /// Ends the mpv process (and its window). The next open starts a new
    /// one.
    ///
    /// # Errors
    ///
    /// [`PlayerError::Busy`] or [`PlayerError::Closed`].
    fn quit(&self) -> Result<(), PlayerError>;

    /// The state as last published.
    fn snapshot(&self) -> Snapshot;

    /// The events. One consumer: every clone of the receiver shares one
    /// queue. States stop being queued once it is half full, and other
    /// events once it is full; what is dropped is counted by the
    /// implementation, and [`Player::snapshot`] still holds the state.
    fn events(&self) -> async_channel::Receiver<PlayerEvent>;
}

/// Queues `event` for the consumer; `false` when it was dropped. A
/// state is only queued while the queue is less than half full: states
/// are coalesced into [`Player::snapshot`] anyway, so a consumer that
/// stalls loses some of them, never the half of the queue kept for
/// discrete events ([`PlayerEvent::Ended`] carries the final counts,
/// which no snapshot keeps).
pub(crate) fn offer(events: &async_channel::Sender<PlayerEvent>, event: PlayerEvent) -> bool {
    if matches!(event, PlayerEvent::State(_))
        && events.capacity().is_some_and(|cap| events.len() >= cap / 2)
    {
        return false;
    }
    match events.try_send(event) {
        Ok(()) | Err(async_channel::TrySendError::Closed(_)) => true,
        Err(async_channel::TrySendError::Full(_)) => false,
    }
}

/// Where a chapter step lands, as mpv 0.42's `add chapter` does (checked
/// by hand): the start of the next chapter, the end of the file after the
/// last one, the start of the chapter before the current, and the start
/// of the file from the first. `None` without chapters, where mpv
/// refuses the step.
pub(crate) fn chapter_target(snapshot: &Snapshot, step: Step) -> Option<f64> {
    let pos = snapshot.position.map_or(0.0, MediaTime::as_secs);
    let starts: Vec<f64> = snapshot
        .chapters
        .chapters
        .iter()
        .map(|c| c.time.as_secs())
        .collect();
    if starts.is_empty() {
        return None;
    }
    let current = starts.iter().rposition(|t| *t <= pos);
    match (step, current) {
        (Step::Next, None) => starts.first().copied(),
        (Step::Next, Some(i)) => starts
            .get(i + 1)
            .copied()
            .or_else(|| snapshot.duration.map(MediaTime::as_secs)),
        (Step::Previous, Some(0) | None) => Some(0.0),
        (Step::Previous, Some(i)) => starts.get(i - 1).copied(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_titles_are_required_and_debug_shows_nothing_of_the_media() {
        let path = &crate::test_paths::abs("/media/Example Show/Example Show - 01.mkv");
        let location = Location::file(path).unwrap();
        assert_eq!(
            Media::new(location.clone(), Container::Matroska, " \n").unwrap_err(),
            MediaError::EmptyTitle
        );
        let media = Media::new(location, Container::Matroska, "Example Show - 01")
            .unwrap()
            .subtitle(
                ExternalTrack::new(
                    Location::file(&crate::test_paths::abs("/media/a.ass")).unwrap(),
                )
                .titled("Example Subs")
                .lang("en"),
            )
            .unwrap();
        let shown = format!("{media:?}");
        assert!(!shown.contains("Example"), "{shown}");
        assert!(!shown.contains("a.ass"), "{shown}");
        assert_eq!(media.title(), "Example Show - 01");
        let url = Location::loopback("http://127.0.0.1:4000/s/abc").unwrap();
        assert_eq!(format!("{url:?}"), "Location::Loopback(..)");
        assert_eq!(
            format!("{:?}", Location::file(path).unwrap()),
            "Location::File(..)"
        );
        assert!(
            shown.starts_with("Media { location: Location::File(..)"),
            "{shown}"
        );
        let track = ExternalTrack::new(url).selected(true);
        assert_eq!(
            format!("{track:?}"),
            "ExternalTrack { location: Location::Loopback(..), select: true, .. }"
        );
        assert_eq!(media.start(), None);
        let resumed = media.clone().start_at(MediaTime::from_secs(61.0).unwrap());
        assert_eq!(resumed.start(), MediaTime::from_secs(61.0));
        assert_eq!(LoadId(7).get(), 7);
        assert_eq!(
            Location::file(Path::new("relative.mkv")),
            Err(TargetError::NotAbsolute)
        );
        assert_eq!(
            Location::loopback("http://example.test/a"),
            Err(TargetError::NotLoopback)
        );
    }

    #[test]
    fn states_fill_half_the_queue_and_the_rest_is_kept_for_events() {
        let (tx, rx) = async_channel::bounded(8);
        let state = || PlayerEvent::State(Box::default());
        let ended = PlayerEvent::FileLoaded { load: LoadId(1) };
        let queued: Vec<bool> = (0..6).map(|_| offer(&tx, state())).collect();
        assert_eq!(queued, [true, true, true, true, false, false]);
        assert!((0..4).all(|_| offer(&tx, ended.clone())));
        assert!(!offer(&tx, ended.clone()));
        assert_eq!(rx.len(), 8);
        drop(rx);
        // A consumer that is gone is not a drop.
        assert!(offer(&tx, ended));
    }

    #[test]
    fn external_tracks_are_capped() {
        let location = Location::file(&crate::test_paths::abs("/media/a.mkv")).unwrap();
        let track =
            ExternalTrack::new(Location::file(&crate::test_paths::abs("/media/a.srt")).unwrap());
        let mut media = Media::new(location, Container::Mp4, "x").unwrap();
        for _ in 0..MAX_EXTERNAL_TRACKS {
            media = media.subtitle(track.clone()).unwrap();
            media = media.audio(track.clone()).unwrap();
        }
        assert_eq!(
            media.clone().subtitle(track.clone()).unwrap_err(),
            MediaError::TooManyTracks
        );
        assert_eq!(media.audio(track).unwrap_err(), MediaError::TooManyTracks);
    }

    #[test]
    fn controls_are_range_checked_before_queueing() {
        for bad in [
            Control::Volume(131.0),
            Control::Speed(0.1),
            Control::SubtitleDelay(f64::NAN),
            Control::Seek {
                to: SeekTo::Relative(f64::INFINITY),
                precision: SeekPrecision::Default,
            },
        ] {
            assert!(
                matches!(bad.check(), Err(PlayerError::Invalid(_))),
                "{bad:?}"
            );
        }
        for good in [
            Control::Volume(130.0),
            Control::Speed(4.0),
            Control::SmallWindow(true),
            Control::SmallWindow(false),
            Control::KeyframeSeeks(true),
        ] {
            assert_eq!(good.check(), Ok(()), "{good:?}");
        }
        assert!(
            Control::Seek {
                to: SeekTo::Relative(5.0),
                precision: SeekPrecision::Default
            }
            .needs_file()
        );
        assert!(!Control::Volume(1.0).needs_file());
        assert!(!Control::Mute(true).needs_file());
        assert!(!Control::Speed(1.0).needs_file());
    }

    #[test]
    fn a_new_load_keeps_only_the_process_and_audio_state() {
        let mut s = Snapshot {
            running: true,
            idle: false,
            volume: 40.0,
            muted: true,
            speed: 1.5,
            position: MediaTime::from_secs(3.0),
            eof: true,
            loaded: true,
            ..Snapshot::default()
        };
        s.new_load(Some(LoadId(7)));
        assert_eq!(s.load, Some(LoadId(7)));
        assert!(s.running && !s.idle && s.muted);
        assert_eq!((s.volume, s.speed), (40.0, 1.5));
        assert_eq!(s.position, None);
        assert!(!s.eof && !s.loaded);
    }
}
