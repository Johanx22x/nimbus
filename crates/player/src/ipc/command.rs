// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Typed commands and their encoding as JSON arrays.

use std::fmt;
use std::path::Path;

use serde_json::{Value, json};

use domain::media::Container;

use super::MAX_TEXT_BYTES;
use super::property::{MediaTime, Property, TrackSelection};
use super::text::{Hidden, clean, hidden};
use super::tracks::TrackId;

/// The longest file path accepted as a [`Target`], in bytes.
const MAX_PATH_BYTES: usize = 4096;

/// The longest loopback URL accepted as a [`Target`], in bytes.
const MAX_URL_BYTES: usize = 2048;

/// The volume range accepted by [`Setting::Volume`]; mpv's own
/// `volume-max` default is 130.
const VOLUME: std::ops::RangeInclusive<f64> = 0.0..=130.0;

/// The speed range accepted by [`Setting::Speed`].
const SPEED: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// The range accepted by [`Setting::SubDelay`], in seconds.
const SUB_DELAY: std::ops::RangeInclusive<f64> = -600.0..=600.0;

/// The range accepted by [`Setting::WindowScale`].
const WINDOW_SCALE: std::ops::RangeInclusive<f64> = 0.1..=4.0;

/// What mpv may load: an absolute local path, or a URL on the loopback
/// interface. Nothing else reaches `loadfile`, `sub-add` or `audio-add`,
/// so mpv's other protocols (`av://`, `fd://`, `edl://`, `memory://`,
/// remote hosts) cannot be named. Its `Debug` output never shows the
/// path or the URL, which may hold a token.
#[derive(Clone, PartialEq, Eq)]
pub struct Target(TargetKind);

#[derive(Clone, PartialEq, Eq)]
enum TargetKind {
    File(String),
    Loopback(String),
}

/// Why a path or URL is not a [`Target`]. It never repeats the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TargetError {
    /// The path is not valid UTF-8, which the JSON protocol cannot carry.
    #[error("the path is not valid UTF-8")]
    NotUtf8,
    /// The path is relative.
    #[error("the path is not absolute")]
    NotAbsolute,
    /// The URL is not `http://` on 127.0.0.1 or `[::1]` with a port.
    #[error("the URL is not a loopback http URL with a port")]
    NotLoopback,
    /// A control character in a path, or a character a URL may not hold.
    #[error("the path or URL holds a character that is not allowed")]
    BadCharacter,
    /// Over 4 KiB for a path, 2 KiB for a URL.
    #[error("the path or URL is too long")]
    TooLong,
    /// The path cannot be resolved or its file read.
    #[error("the file cannot be read")]
    Unreadable,
    /// The path names a folder, a device, a pipe or a socket, or lies
    /// under `/proc`, `/dev` or `/sys`.
    #[error("the path is not a regular file")]
    NotRegularFile,
}

impl Target {
    /// A local file: `path` resolved to its canonical form (no links,
    /// `.` or `..` left), which must name a regular file outside
    /// `/proc`, `/dev` and `/sys`. So a folder (which mpv would play as
    /// a playlist of everything in it), a device, a pipe, or a
    /// `/proc/self/fd` or `/dev/fd` link to an open descriptor cannot
    /// be loaded. The file is checked now, and mpv opens it later; a
    /// file swapped in between is the caller's own folder's problem.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unreadable`] when the path cannot be resolved or
    /// read, [`TargetError::NotRegularFile`] for anything but a regular
    /// file, and as the path checks: not UTF-8, too long, or holding a
    /// control character.
    pub fn file(path: &Path) -> Result<Self, TargetError> {
        let canonical = std::fs::canonicalize(path).map_err(|_| TargetError::Unreadable)?;
        let meta = std::fs::metadata(&canonical).map_err(|_| TargetError::Unreadable)?;
        if !meta.is_file() || special(&canonical) {
            return Err(TargetError::NotRegularFile);
        }
        Self::file_path(&canonical)
    }

    /// The path checks of [`Target::file`] alone, without touching the
    /// file system: absolute, UTF-8, at most 4 KiB, no control
    /// characters. Absolute means starting with `/` on Unix, and on
    /// Windows a drive letter, a colon and a separator (the `\\?\` that
    /// canonical paths carry is dropped first), so neither a protocol
    /// (`fd://`, `av://`), `-`, a device (`\\.\`) nor a network share
    /// can be named.
    pub(crate) fn file_path(path: &Path) -> Result<Self, TargetError> {
        let s = path.to_str().ok_or(TargetError::NotUtf8)?;
        let s = local_form(s).ok_or(TargetError::NotAbsolute)?;
        if s.len() > MAX_PATH_BYTES {
            return Err(TargetError::TooLong);
        }
        if s.chars().any(char::is_control) {
            return Err(TargetError::BadCharacter);
        }
        Ok(Self(TargetKind::File(s.to_owned())))
    }

    /// An `http://` URL on 127.0.0.1 or `[::1]`, with an explicit port
    /// and a path.
    ///
    /// # Errors
    ///
    /// When the scheme, host or port is not that, the URL is too long, or
    /// it holds a character outside the URL set (no spaces, quotes,
    /// angle brackets, backslashes or controls).
    pub fn loopback(url: &str) -> Result<Self, TargetError> {
        if url.len() > MAX_URL_BYTES {
            return Err(TargetError::TooLong);
        }
        let rest = url
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| url.strip_prefix("http://[::1]:"))
            .ok_or(TargetError::NotLoopback)?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (port, path) = rest.split_at(digits);
        if digits > 5 || !port.parse::<u16>().is_ok_and(|p| p > 0) || !path.starts_with('/') {
            return Err(TargetError::NotLoopback);
        }
        if !path.bytes().all(url_byte) {
            return Err(TargetError::BadCharacter);
        }
        Ok(Self(TargetKind::Loopback(url.to_owned())))
    }

    /// Whether this is a local file.
    #[must_use]
    pub fn is_file(&self) -> bool {
        matches!(self.0, TargetKind::File(_))
    }

    /// The local file's path.
    pub(crate) fn local_path(&self) -> Option<&Path> {
        match &self.0 {
            TargetKind::File(s) => Some(Path::new(s)),
            TargetKind::Loopback(_) => None,
        }
    }

    /// The loopback URL's port (checked when it was made).
    pub(crate) fn port(&self) -> Option<u16> {
        let TargetKind::Loopback(url) = &self.0 else {
            return None;
        };
        let rest = url
            .strip_prefix("http://127.0.0.1:")
            .or_else(|| url.strip_prefix("http://[::1]:"))?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        rest[..digits].parse().ok()
    }

    fn as_str(&self) -> &str {
        match &self.0 {
            TargetKind::File(s) | TargetKind::Loopback(s) => s,
        }
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            TargetKind::File(_) => f.write_str("Target::File(..)"),
            TargetKind::Loopback(_) => f.write_str("Target::Loopback(..)"),
        }
    }
}

/// Unreserved and reserved URL characters, and `%` for escapes.
fn url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&b)
}

/// How `loadfile` places the file in the playlist. No mode adds the
/// `play` flag: `append+play` needs mpv 0.42, newer than
/// [`crate::process::MIN_VERSION`], and the older `append-play` is
/// deprecated there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadMode {
    /// Stop what plays and play this (`replace`).
    Replace,
    /// Add it at the end (`append`).
    Append,
}

/// A demuxer mpv may be told to use for one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demuxer {
    /// mpv's own Matroska reader (`mkv`).
    Mkv,
    /// libavformat (`lavf`), held to the launch set's format allowlist.
    Lavf,
}

impl Demuxer {
    fn name(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Lavf => "lavf",
        }
    }
}

/// The demuxers for one `loadfile`, passed as its per-file options so
/// they last for that file only. `None` leaves mpv's probing, which the
/// launch set's libavformat allowlist still bounds. Pinning the main
/// demuxer keeps a file that fails one reader from falling through to
/// probing by another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Demuxers {
    /// `demuxer`: the file itself.
    pub main: Option<Demuxer>,
    /// `sub-demuxer`: external subtitle files added while it plays.
    pub sub: Option<Demuxer>,
    /// `audio-demuxer`: external audio files added while it plays.
    pub audio: Option<Demuxer>,
}

impl Demuxers {
    /// A Matroska or `WebM` file: mpv's own reader, external tracks
    /// through libavformat.
    pub const MATROSKA: Self = Self {
        main: Some(Demuxer::Mkv),
        sub: Some(Demuxer::Lavf),
        audio: Some(Demuxer::Lavf),
    };

    /// An MP4 file: libavformat for it and its external tracks.
    pub const MP4: Self = Self {
        main: Some(Demuxer::Lavf),
        sub: Some(Demuxer::Lavf),
        audio: Some(Demuxer::Lavf),
    };

    /// The per-file option list, or `None` when nothing is set. Fixed
    /// words only, so nothing needs escaping.
    fn options(self) -> Option<String> {
        let list: Vec<String> = [
            ("demuxer", self.main),
            ("sub-demuxer", self.sub),
            ("audio-demuxer", self.audio),
        ]
        .into_iter()
        .filter_map(|(key, d)| d.map(|d| format!("{key}={}", d.name())))
        .collect();
        (!list.is_empty()).then(|| list.join(","))
    }
}

impl Demuxers {
    /// The demuxers for a file whose container was recognised by
    /// [`domain::media::sniff`]: mpv never probes it by content.
    #[must_use]
    pub const fn for_container(container: Container) -> Self {
        match container {
            Container::Matroska | Container::WebM => Self::MATROSKA,
            Container::Mp4 => Self::MP4,
        }
    }
}

/// The title mpv shows for a file (`force-media-title`): cleaned and
/// capped like text from mpv, and never empty. mpv reads an empty title
/// as unset and shows the file name, which for a stream comes from its
/// URL, so a load cannot be built without one. `Debug` shows its length
/// only.
#[derive(Clone, PartialEq, Eq)]
pub struct MediaTitle(String);

impl MediaTitle {
    /// `title` cleaned to one line and cut to [`MAX_TEXT_BYTES`];
    /// `None` when nothing visible is left.
    #[must_use]
    pub fn new(title: &str) -> Option<Self> {
        clean(title, MAX_TEXT_BYTES).map(Self)
    }

    /// The cleaned title.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for MediaTitle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MediaTitle").field(&Hidden(&self.0)).finish()
    }
}

/// A folder of fonts for ASS subtitles (`sub-fonts-dir`), such as the
/// fonts that came with a torrent. Resolved to its canonical form, which
/// must be a folder outside `/proc`, `/dev` and `/sys`. `Debug` never
/// shows the path.
#[derive(Clone, PartialEq, Eq)]
pub struct FontsDir(String);

impl FontsDir {
    /// `path` as a fonts folder.
    ///
    /// # Errors
    ///
    /// [`TargetError::Unreadable`] when it cannot be resolved,
    /// [`TargetError::NotRegularFile`] when it is not a folder or lies
    /// under `/proc`, `/dev` or `/sys`, and as the path checks of
    /// [`Target::file`].
    pub fn new(path: &Path) -> Result<Self, TargetError> {
        let canonical = std::fs::canonicalize(path).map_err(|_| TargetError::Unreadable)?;
        let meta = std::fs::metadata(&canonical).map_err(|_| TargetError::Unreadable)?;
        if !meta.is_dir() || special(&canonical) {
            return Err(TargetError::NotRegularFile);
        }
        Ok(Self(Target::file_path(&canonical)?.as_str().to_owned()))
    }
}

impl FontsDir {
    /// The canonical folder.
    pub(crate) fn path(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Debug for FontsDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FontsDir(..)")
    }
}

/// The options one `loadfile` sets for its file alone. mpv resets each
/// of them when the file is unloaded, so nothing carries over to the
/// next episode. The title is required: every load names what plays.
#[derive(Clone, Debug, PartialEq)]
pub struct FileOptions {
    /// `force-media-title`.
    pub title: MediaTitle,
    /// `demuxer`, `sub-demuxer`, `audio-demuxer`.
    pub demuxers: Demuxers,
    /// `start`: where playback begins.
    pub start: Option<MediaTime>,
    /// `hr-seek`: keyframe seeks (`no`) while a stream is incomplete.
    pub hr_seek: Option<HrSeek>,
    /// `sub-fonts-dir`.
    pub fonts_dir: Option<FontsDir>,
}

impl FileOptions {
    /// Options with `title` and nothing else set.
    #[must_use]
    pub fn new(title: MediaTitle) -> Self {
        Self {
            title,
            demuxers: Demuxers::default(),
            start: None,
            hr_seek: None,
            fonts_dir: None,
        }
    }

    /// The per-file option list. Free text (the title, the fonts path)
    /// is quoted as `%<bytes>%<text>`, mpv's length-prefixed form, so a
    /// comma, `=`, quote or bracket in it cannot end the value or start
    /// another option.
    pub(crate) fn encode(&self) -> String {
        let mut list: Vec<String> = Vec::new();
        list.extend(self.demuxers.options());
        list.push(format!("force-media-title={}", quoted(self.title.as_str())));
        if let Some(start) = self.start {
            list.push(format!("start={:.3}", start.as_secs()));
        }
        if let Some(hr_seek) = self.hr_seek {
            list.push(format!("hr-seek={}", hr_seek.name()));
        }
        if let Some(dir) = &self.fonts_dir {
            list.push(format!("sub-fonts-dir={}", quoted(&dir.0)));
        }
        list.join(",")
    }
}

/// `s` in mpv's length-prefixed quoting: `%<bytes>%` and the text.
fn quoted(s: &str) -> String {
    format!("%{}%{s}", s.len())
}

/// `s` as mpv is given it, when it is an absolute local path.
#[cfg(unix)]
fn local_form(s: &str) -> Option<&str> {
    s.starts_with('/').then_some(s)
}

/// `s` as mpv is given it, when it is an absolute path on a drive: a
/// letter, a colon and a separator, with the verbatim prefix of a
/// canonical path dropped.
#[cfg(windows)]
fn local_form(s: &str) -> Option<&str> {
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    match s.as_bytes() {
        [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic() => Some(s),
        _ => None,
    }
}

/// Under `/proc`, `/dev` or `/sys`. Nothing on Windows, where devices
/// are not on a drive and [`local_form`] refuses them.
fn special(path: &Path) -> bool {
    cfg!(unix)
        && ["/proc", "/dev", "/sys"]
            .iter()
            .any(|root| path.starts_with(root))
}

/// Where `seek` goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTarget {
    /// To this time.
    Absolute(MediaTime),
    /// This many seconds forward, or back when negative; finite and
    /// under 48 hours either way.
    Relative(f64),
    /// To this percentage of the file, 0 to 100.
    Percent(f64),
}

/// How exact a seek is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPrecision {
    /// mpv's default for the kind of seek.
    Default,
    /// To a keyframe (fast).
    Keyframes,
    /// To the exact frame (slower).
    Exact,
}

/// `hr-seek`: when seeks are exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HrSeek {
    /// `default`: exact for absolute seeks only.
    Default,
    /// `yes`: always exact.
    Yes,
    /// `no`: never exact.
    No,
    /// `absolute`: exact for absolute seeks.
    Absolute,
}

impl HrSeek {
    fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Yes => "yes",
            Self::No => "no",
            Self::Absolute => "absolute",
        }
    }
}

/// Which way a chapter or frame step goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next one.
    Next,
    /// The previous one.
    Previous,
}

/// What a screenshot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenshotKind {
    /// The video with its subtitles (`subtitles`).
    WithSubtitles,
    /// The video alone (`video`).
    Video,
    /// The window as shown, with the on-screen display (`window`).
    Window,
}

/// A property set with `set_property`, with a value of its own type.
/// `Debug` shows a title's length, never the title.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum Setting {
    /// `pause`.
    Pause(bool),
    /// `mute`.
    Mute(bool),
    /// `volume`, 0 to 130.
    Volume(f64),
    /// `speed`, 0.25 to 4.
    Speed(f64),
    /// `sid`.
    Sid(TrackSelection),
    /// `aid`.
    Aid(TrackSelection),
    /// `vid`.
    Vid(TrackSelection),
    /// `force-media-title`, cleaned and capped like text from mpv. A
    /// title with nothing visible left is refused: mpv would read an
    /// empty one as unset and show the file name, which for a stream is
    /// taken from its URL.
    ForceMediaTitle(String),
    /// `hr-seek`.
    HrSeek(HrSeek),
    /// `sub-visibility`.
    SubVisibility(bool),
    /// `sub-delay`, in seconds, -600 to 600.
    SubDelay(f64),
    /// `window-scale`, 0.1 to 4: the window's size against the video's.
    WindowScale(f64),
}

impl fmt::Debug for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pause(b) => f.debug_tuple("Pause").field(b).finish(),
            Self::Mute(b) => f.debug_tuple("Mute").field(b).finish(),
            Self::Volume(v) => f.debug_tuple("Volume").field(v).finish(),
            Self::Speed(s) => f.debug_tuple("Speed").field(s).finish(),
            Self::Sid(t) => f.debug_tuple("Sid").field(t).finish(),
            Self::Aid(t) => f.debug_tuple("Aid").field(t).finish(),
            Self::Vid(t) => f.debug_tuple("Vid").field(t).finish(),
            Self::ForceMediaTitle(t) => f.debug_tuple("ForceMediaTitle").field(&Hidden(t)).finish(),
            Self::HrSeek(h) => f.debug_tuple("HrSeek").field(h).finish(),
            Self::SubVisibility(b) => f.debug_tuple("SubVisibility").field(b).finish(),
            Self::SubDelay(d) => f.debug_tuple("SubDelay").field(d).finish(),
            Self::WindowScale(w) => f.debug_tuple("WindowScale").field(w).finish(),
        }
    }
}

/// A property `cycle` steps through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cyclable {
    /// `pause`.
    Pause,
    /// `mute`.
    Mute,
    /// `sub`: the subtitle track, then none.
    Sub,
    /// `audio`: the audio track.
    Audio,
    /// `video`: the video track.
    Video,
}

/// Which way `cycle` steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// `up`.
    Up,
    /// `down`.
    Down,
}

/// What `sub-add` and `audio-add` do with the new track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddFlag {
    /// Select it (`select`).
    Select,
    /// Leave the choice to mpv (`auto`).
    Auto,
    /// Select an already added track of the same file instead of adding
    /// it again (`cached`).
    Cached,
}

/// A command for mpv. Each is sent as a JSON array with one argument
/// per element. `Debug` shows no path, URL, title or language; log
/// [`Command::name`] where a log line needs the command.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum Command {
    /// `loadfile`.
    LoadFile {
        /// What to load.
        target: Target,
        /// Where it goes in the playlist.
        mode: LoadMode,
        /// The options for this file alone, its title among them.
        options: FileOptions,
    },
    /// `seek`.
    Seek {
        /// Where to.
        to: SeekTarget,
        /// How exact.
        precision: SeekPrecision,
    },
    /// `set_property`.
    Set(Setting),
    /// `get_property`; the reply holds the checked value.
    Get(Property),
    /// `cycle`.
    Cycle {
        /// The property.
        property: Cyclable,
        /// Which way.
        direction: Direction,
    },
    /// `sub-add`.
    SubAdd {
        /// The subtitle file.
        target: Target,
        /// Whether to select it.
        flag: AddFlag,
        /// A title for the track list, cleaned and capped.
        title: Option<String>,
        /// A language tag, cleaned and capped.
        lang: Option<String>,
    },
    /// `audio-add`.
    AudioAdd {
        /// The audio file.
        target: Target,
        /// Whether to select it.
        flag: AddFlag,
        /// A title for the track list, cleaned and capped.
        title: Option<String>,
        /// A language tag, cleaned and capped.
        lang: Option<String>,
    },
    /// `sub-remove`: an external subtitle track.
    SubRemove(TrackId),
    /// `audio-remove`: an external audio track.
    AudioRemove(TrackId),
    /// `add chapter 1` or `add chapter -1`: the next or previous
    /// chapter.
    ChapterStep(Step),
    /// `frame-step` or `frame-back-step`: one frame, then paused.
    FrameStep(Step),
    /// `screenshot`, into the launch set's folder and file name.
    Screenshot(ScreenshotKind),
    /// `stop`: unload the file and go idle.
    Stop,
    /// `quit`, with an exit code.
    Quit(Option<u8>),
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoadFile {
                target,
                mode,
                options,
            } => f
                .debug_struct("LoadFile")
                .field("target", target)
                .field("mode", mode)
                .field("options", options)
                .finish(),
            Self::Seek { to, precision } => f
                .debug_struct("Seek")
                .field("to", to)
                .field("precision", precision)
                .finish(),
            Self::Set(s) => f.debug_tuple("Set").field(s).finish(),
            Self::Get(p) => f.debug_tuple("Get").field(p).finish(),
            Self::Cycle {
                property,
                direction,
            } => f
                .debug_struct("Cycle")
                .field("property", property)
                .field("direction", direction)
                .finish(),
            Self::SubAdd {
                target,
                flag,
                title,
                lang,
            }
            | Self::AudioAdd {
                target,
                flag,
                title,
                lang,
            } => f
                .debug_struct(if matches!(self, Self::SubAdd { .. }) {
                    "SubAdd"
                } else {
                    "AudioAdd"
                })
                .field("target", target)
                .field("flag", flag)
                .field("title", &hidden(title.as_ref()))
                .field("lang", &hidden(lang.as_ref()))
                .finish(),
            Self::SubRemove(id) => f.debug_tuple("SubRemove").field(id).finish(),
            Self::AudioRemove(id) => f.debug_tuple("AudioRemove").field(id).finish(),
            Self::ChapterStep(s) => f.debug_tuple("ChapterStep").field(s).finish(),
            Self::FrameStep(s) => f.debug_tuple("FrameStep").field(s).finish(),
            Self::Screenshot(k) => f.debug_tuple("Screenshot").field(k).finish(),
            Self::Stop => f.write_str("Stop"),
            Self::Quit(code) => f.debug_tuple("Quit").field(code).finish(),
        }
    }
}

/// Why a command could not be encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EncodeError {
    /// A number is not finite or out of the command's range.
    #[error("{0} is out of range")]
    OutOfRange(&'static str),
    /// A text argument has nothing visible left after cleaning.
    #[error("{0} is empty")]
    Empty(&'static str),
}

impl Command {
    /// The command's name, safe to log: never an argument.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::LoadFile { .. } => "loadfile",
            Self::Seek { .. } => "seek",
            Self::Set(_) => "set_property",
            Self::Get(_) => "get_property",
            Self::Cycle { .. } => "cycle",
            Self::SubAdd { .. } => "sub-add",
            Self::AudioAdd { .. } => "audio-add",
            Self::SubRemove(_) => "sub-remove",
            Self::AudioRemove(_) => "audio-remove",
            Self::ChapterStep(_) => "add",
            Self::FrameStep(Step::Next) => "frame-step",
            Self::FrameStep(Step::Previous) => "frame-back-step",
            Self::Screenshot(_) => "screenshot",
            Self::Stop => "stop",
            Self::Quit(_) => "quit",
        }
    }

    /// The command as the array mpv receives: the name, then one element
    /// per argument.
    pub(crate) fn args(&self) -> Result<Vec<Value>, EncodeError> {
        let name = json!(self.name());
        Ok(match self {
            Self::LoadFile {
                target,
                mode,
                options,
            } => load_file(name, target, *mode, options),
            Self::Seek { to, precision } => seek(name, *to, *precision)?,
            Self::Set(setting) => {
                let (prop, value) = setting.encode()?;
                vec![name, json!(prop), value]
            }
            Self::Get(property) => vec![name, json!(property.name())],
            Self::Cycle {
                property,
                direction,
            } => {
                let prop = match property {
                    Cyclable::Pause => "pause",
                    Cyclable::Mute => "mute",
                    Cyclable::Sub => "sub",
                    Cyclable::Audio => "audio",
                    Cyclable::Video => "video",
                };
                let dir = match direction {
                    Direction::Up => "up",
                    Direction::Down => "down",
                };
                vec![name, json!(prop), json!(dir)]
            }
            Self::SubAdd {
                target,
                flag,
                title,
                lang,
            }
            | Self::AudioAdd {
                target,
                flag,
                title,
                lang,
            } => {
                let flag = match flag {
                    AddFlag::Select => "select",
                    AddFlag::Auto => "auto",
                    AddFlag::Cached => "cached",
                };
                let title = title.as_deref().and_then(|t| clean(t, MAX_TEXT_BYTES));
                let lang = lang.as_deref().and_then(|l| clean(l, super::MAX_TAG_BYTES));
                let mut args = vec![name, json!(target.as_str()), json!(flag)];
                // Positional: a language needs a title before it.
                if title.is_some() || lang.is_some() {
                    args.push(json!(title.unwrap_or_default()));
                }
                if let Some(lang) = lang {
                    args.push(json!(lang));
                }
                args
            }
            Self::SubRemove(id) | Self::AudioRemove(id) => vec![name, json!(id.get())],
            Self::ChapterStep(step) => vec![
                name,
                json!("chapter"),
                json!(match step {
                    Step::Next => 1,
                    Step::Previous => -1,
                }),
            ],
            Self::Screenshot(kind) => vec![
                name,
                json!(match kind {
                    ScreenshotKind::WithSubtitles => "subtitles",
                    ScreenshotKind::Video => "video",
                    ScreenshotKind::Window => "window",
                }),
            ],
            Self::FrameStep(_) | Self::Stop => vec![name],
            Self::Quit(code) => {
                let mut args = vec![name];
                if let Some(code) = code {
                    args.push(json!(code));
                }
                args
            }
        })
    }
}

fn seek(name: Value, to: SeekTarget, precision: SeekPrecision) -> Result<Vec<Value>, EncodeError> {
    let (secs, mode) = match to {
        SeekTarget::Absolute(t) => (t.as_secs(), "absolute"),
        SeekTarget::Relative(s) => {
            if !(s.is_finite() && s.abs() < super::MAX_MEDIA_SECONDS) {
                return Err(EncodeError::OutOfRange("seek offset"));
            }
            (s, "relative")
        }
        SeekTarget::Percent(p) => {
            if !(0.0..=100.0).contains(&p) {
                return Err(EncodeError::OutOfRange("seek percentage"));
            }
            (p, "absolute-percent")
        }
    };
    let flags = match precision {
        SeekPrecision::Default => mode.to_owned(),
        SeekPrecision::Keyframes => format!("{mode}+keyframes"),
        SeekPrecision::Exact => format!("{mode}+exact"),
    };
    Ok(vec![name, json!(secs), json!(flags)])
}

fn load_file(name: Value, target: &Target, mode: LoadMode, options: &FileOptions) -> Vec<Value> {
    let mode = match mode {
        LoadMode::Replace => "replace",
        LoadMode::Append => "append",
    };
    // `loadfile <url> <flags> <index> <options>`; -1 is "no index"
    // (mpv 0.38 and later).
    vec![
        name,
        json!(target.as_str()),
        json!(mode),
        json!(-1),
        json!(options.encode()),
    ]
}

impl Setting {
    fn encode(&self) -> Result<(&'static str, Value), EncodeError> {
        Ok(match self {
            Self::Pause(b) => ("pause", json!(b)),
            Self::Mute(b) => ("mute", json!(b)),
            Self::Volume(v) => {
                if !VOLUME.contains(v) {
                    return Err(EncodeError::OutOfRange("volume"));
                }
                ("volume", json!(v))
            }
            Self::Speed(s) => {
                if !SPEED.contains(s) {
                    return Err(EncodeError::OutOfRange("speed"));
                }
                ("speed", json!(s))
            }
            Self::Sid(t) => ("sid", selection(*t)),
            Self::Aid(t) => ("aid", selection(*t)),
            Self::Vid(t) => ("vid", selection(*t)),
            Self::ForceMediaTitle(t) => (
                "force-media-title",
                json!(clean(t, MAX_TEXT_BYTES).ok_or(EncodeError::Empty("media title"))?),
            ),
            Self::HrSeek(h) => ("hr-seek", json!(h.name())),
            Self::SubVisibility(b) => ("sub-visibility", json!(b)),
            Self::SubDelay(d) => {
                if !SUB_DELAY.contains(d) {
                    return Err(EncodeError::OutOfRange("subtitle delay"));
                }
                ("sub-delay", json!(d))
            }
            Self::WindowScale(w) => {
                if !WINDOW_SCALE.contains(w) {
                    return Err(EncodeError::OutOfRange("window scale"));
                }
                ("window-scale", json!(w))
            }
        })
    }
}

fn selection(t: TrackSelection) -> Value {
    match t {
        TrackSelection::Off => json!("no"),
        TrackSelection::Auto => json!("auto"),
        TrackSelection::Id(id) => json!(id.get()),
    }
}

/// One request line: `{"command": [...], "request_id": id}` and a
/// newline. `serde_json` escapes every control character, so the line
/// holds no other newline.
pub(crate) fn request_line(args: &[Value], request_id: u64) -> Vec<u8> {
    let mut line = serde_json::to_vec(&json!({"command": args, "request_id": request_id}))
        .expect("a JSON value with string keys always serialises");
    line.push(b'\n');
    line
}
