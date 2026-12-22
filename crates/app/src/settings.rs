// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The small settings store: a TOML file in the XDG config directory
//! (`~/.config/<binary>/settings.toml`). It holds UI preferences and the
//! window geometry only; the library lives in the storage crate's database.
//!
//! Unknown keys are ignored and missing ones take their defaults, so older
//! and newer versions can share the file. A file that does not parse is
//! left alone: the app runs with defaults and does not overwrite it.

use std::{
    fs,
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

use domain::product;
use serde::{Deserialize, Serialize};

/// Everything the store keeps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// UI language as a language tag (`en`, `es`), or `None` for the
    /// system's.
    pub language: Option<String>,
    /// Frame pacing.
    pub performance: Performance,
    /// The main window's last geometry.
    pub window: Option<WindowGeometry>,
    /// The library folders.
    pub library: LibrarySettings,
    /// Reader defaults.
    pub reader: ReaderSettings,
    /// The first-run step to show, while the first run is not finished.
    /// `None` once it is, and for files from before it existed.
    pub first_run: Option<FirstRunStep>,
    /// Whether the notice before the first download was answered (flow
    /// F5): it is shown once.
    pub download_notice_seen: bool,
    /// Which Home sections show, in which order.
    pub home: HomeSettings,
    /// What the reader remembers per work.
    pub reading: ReadingMemory,
    /// The sidebar's state.
    pub sidebar: SidebarSettings,
    /// How the download engine reaches the network.
    pub network: NetworkPrefs,
}

/// The download engine's network choices the user makes. Saved as
/// `[network]`. Settings → Network edits them (M2 plan, PR 17); every
/// other engine setting keeps the engine's safe default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkPrefs {
    /// Connect to peers on this machine or the local network, and let
    /// them connect. Off by default: a torrent from a public feed must
    /// not make the engine probe the user's LAN.
    pub allow_lan: bool,
}

impl NetworkPrefs {
    /// The engine's settings for these choices.
    #[must_use]
    pub fn engine_settings(&self) -> torrent::NetworkSettings {
        torrent::NetworkSettings {
            allow_lan: self.allow_lan,
            ..torrent::NetworkSettings::default()
        }
    }
}

/// The sidebar, as the user left it. Saved as `[sidebar]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSettings {
    /// Folded to its rail of icons. Expanded by default; a window too
    /// narrow for the full sidebar shows the rail whatever this says.
    pub collapsed: bool,
}

/// How the reader lays a book out. The settings file names modes by
/// [`ReadingMode::key`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadingMode {
    /// One page at a time.
    #[default]
    Single,
    /// Two pages side by side.
    Spread,
    /// One vertical strip.
    Webtoon,
}

impl ReadingMode {
    /// Every mode.
    pub const ALL: [Self; 3] = [Self::Single, Self::Spread, Self::Webtoon];

    /// The mode's name in the settings file.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Spread => "spread",
            Self::Webtoon => "webtoon",
        }
    }

    /// The mode a name in the settings file stands for, if this version
    /// knows it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }
}

/// The reader's memory: the layout mode last used for each work, by the
/// work's library id. Saved as `[reading.modes]`. Works not listed, or
/// listed with a mode this version does not know, open in the default of
/// [`ReaderSettings::mode`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadingMemory {
    /// Mode names by work id, both as strings: TOML keys are strings, and
    /// a name from a newer version must not break the file.
    pub modes: std::collections::BTreeMap<String, String>,
}

impl ReadingMemory {
    /// The mode `work` was last read in, if it was chosen for it and
    /// this version knows it.
    #[must_use]
    pub fn mode(&self, work: domain::ids::WorkId) -> Option<ReadingMode> {
        self.modes
            .get(&work.raw().to_string())
            .and_then(|k| ReadingMode::from_key(k))
    }

    /// Remembers `mode` for `work`: a choice made for the work outlives a
    /// later change of the default.
    pub fn set_mode(&mut self, work: domain::ids::WorkId, mode: ReadingMode) {
        self.modes
            .insert(work.raw().to_string(), mode.key().to_owned());
    }
}

/// A section of Home. The settings file names sections by
/// [`HomeSection::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HomeSection {
    /// The Spotlight carousel.
    Spotlight,
    /// The next episode of each show being watched that is still airing,
    /// soonest first.
    Airing,
    /// Anime being watched that are not airing.
    AnimeInProgress,
    /// Manga being read.
    MangaInProgress,
    /// Seven days of episodes from the user's lists.
    ThisWeek,
    /// What is new in the library folders.
    RecentlyAdded,
    /// One row of what is trending on the tracker now.
    Trending,
}

impl HomeSection {
    /// Every section, in the default order.
    pub const ALL: [Self; 7] = [
        Self::Spotlight,
        Self::Airing,
        Self::AnimeInProgress,
        Self::MangaInProgress,
        Self::ThisWeek,
        Self::RecentlyAdded,
        Self::Trending,
    ];

    /// The section's name in the settings file.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Spotlight => "spotlight",
            Self::Airing => "airing",
            Self::AnimeInProgress => "anime_in_progress",
            Self::MangaInProgress => "manga_in_progress",
            Self::ThisWeek => "this_week",
            Self::RecentlyAdded => "recently_added",
            Self::Trending => "trending",
        }
    }

    /// The section a name in the settings file stands for, if this
    /// version knows it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// Whether the section shows until the user hides it. "This week"
    /// starts hidden: "Airing" carries its countdowns.
    #[must_use]
    pub fn shown_by_default(self) -> bool {
        self != Self::ThisWeek
    }
}

/// Home's layout, by section name. A section missing from `order` goes
/// right after the section before it in the default order, so a section
/// added later shows up where it belongs without a migration; names this
/// version does not know are kept as they are, so a newer version finds
/// its sections where it left them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeSettings {
    /// Section names in the order the user put them.
    pub order: Vec<String>,
    /// Names of the sections the user hid.
    pub hidden: Vec<String>,
    /// Names of the sections hidden by default that the user showed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<String>,
}

impl HomeSettings {
    /// Every known section once, in display order, with whether it shows.
    #[must_use]
    pub fn layout(&self) -> Vec<(HomeSection, bool)> {
        let mut out: Vec<HomeSection> = Vec::new();
        for s in self.order.iter().filter_map(|k| HomeSection::from_key(k)) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        for (at, s) in HomeSection::ALL.into_iter().enumerate() {
            if out.contains(&s) {
                continue;
            }
            // Right after the section before it by default, which is
            // placed by now; the first one goes first.
            let after = at
                .checked_sub(1)
                .and_then(|p| out.iter().position(|o| *o == HomeSection::ALL[p]))
                .map_or(0, |p| p + 1);
            out.insert(after, s);
        }
        out.into_iter().map(|s| (s, self.is_shown(s))).collect()
    }

    fn is_shown(&self, section: HomeSection) -> bool {
        let key = section.key();
        if self.hidden.iter().any(|h| h == key) {
            return false;
        }
        section.shown_by_default() || self.shown.iter().any(|h| h == key)
    }

    /// Shows a hidden section, or hides a shown one.
    pub fn toggle(&mut self, section: HomeSection) {
        let key = section.key();
        if self.is_shown(section) {
            self.shown.retain(|h| h != key);
            if section.shown_by_default() {
                self.hidden.push(key.to_owned());
            }
        } else {
            self.hidden.retain(|h| h != key);
            if !section.shown_by_default() {
                self.shown.push(key.to_owned());
            }
        }
    }

    /// Moves `section` one place up (`by` -1) or down (`by` 1) among the
    /// known sections, if it can. Unknown names keep their places.
    pub fn shift(&mut self, section: HomeSection, by: isize) {
        let mut known: Vec<HomeSection> = self.layout().into_iter().map(|(s, _)| s).collect();
        let Some(at) = known.iter().position(|s| *s == section) else {
            return;
        };
        let Some(to) = at.checked_add_signed(by).filter(|to| *to < known.len()) else {
            return;
        };
        known.swap(at, to);
        // Known names fill the slots known names held; unknown ones stay.
        let mut next = known.into_iter();
        let mut order: Vec<String> = Vec::new();
        for key in &self.order {
            if HomeSection::from_key(key).is_some() {
                if let Some(s) = next.next() {
                    order.push(s.key().to_owned());
                }
            } else if !order.contains(key) {
                order.push(key.clone());
            }
        }
        order.extend(next.map(|s| s.key().to_owned()));
        self.order = order;
    }
}

/// The steps of the first run, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstRunStep {
    /// What the app is.
    #[default]
    Welcome,
    /// Add library folders.
    Folders,
    /// Connect the tracker, or skip it.
    Tracker,
    /// Ready.
    Done,
}

impl FirstRunStep {
    /// The step after this one; `None` after the last.
    #[must_use]
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::Folders),
            Self::Folders => Some(Self::Tracker),
            Self::Tracker => Some(Self::Done),
            Self::Done => None,
        }
    }

    /// The step before this one; `None` before the first.
    #[must_use]
    pub fn previous(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::Folders => Some(Self::Welcome),
            Self::Tracker => Some(Self::Folders),
            Self::Done => Some(Self::Tracker),
        }
    }
}

/// How the reader lays pages out by default, for books that do not say
/// their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSettings {
    /// Page layout.
    pub mode: ReadMode,
    /// Right to left page order, the way most manga reads.
    pub rtl: bool,
    /// How a page fits the view.
    pub fit: PageFit,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            mode: ReadMode::default(),
            rtl: true,
            fit: PageFit::default(),
        }
    }
}

/// Page layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    /// One page at a time.
    #[default]
    Single,
    /// Two pages side by side.
    Spread,
    /// One long vertical strip.
    Webtoon,
}

/// How a page fits the view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageFit {
    /// The whole page is visible.
    #[default]
    Page,
    /// The page fills the width.
    Width,
    /// The page fills the height.
    Height,
}

/// The library folders, scanned at start. The settings screen and the
/// first run edit them; relative paths are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Absolute paths of the folders.
    pub folders: Vec<PathBuf>,
    /// The managed folder downloaded manga goes to (ADR 0020), absolute;
    /// `None`, or a relative path, means `~/Manga`. The engine keeps its
    /// own files in `.engine` inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloads_folder: Option<PathBuf>,
}

impl LibrarySettings {
    /// The managed downloads folder, or `None` without a home directory.
    #[must_use]
    pub fn downloads_folder(&self) -> Option<PathBuf> {
        match &self.downloads_folder {
            Some(path) if path.is_absolute() => Some(path.clone()),
            _ => directories::UserDirs::new().map(|dirs| dirs.home_dir().join("Manga")),
        }
    }

    /// The download engine's root inside the downloads folder (ADR 0020).
    #[must_use]
    pub fn engine_root(&self) -> Option<PathBuf> {
        self.downloads_folder().map(|folder| folder.join(".engine"))
    }
}

/// Frame pacing. The embedded player will lift the unfocused-window cap
/// while video plays (spike S1, finding 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    /// Minimum frame interval of an unfocused window, in milliseconds.
    /// Absent means GPUI's default (about 30 fps); 0 means no cap. Other
    /// values are clamped to [`INACTIVE_FRAME_MS`].
    pub inactive_frame_interval_ms: Option<u32>,
}

/// The unfocused-window frame caps accepted, in milliseconds: from 250 fps,
/// faster than common displays, down to one frame a second, so a typo
/// cannot leave an unfocused window that never redraws.
pub const INACTIVE_FRAME_MS: std::ops::RangeInclusive<u32> = 4..=1000;

/// A window's size and position in logical pixels. Wayland does not let
/// clients place windows, so the position only applies on X11.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// Whether the window was maximized; the size is then the restore size.
    #[serde(default)]
    pub maximized: bool,
}

/// Sizes outside this range are ignored, so a broken file cannot open an
/// invisible or huge window.
const MIN_SIDE: f32 = 320.0;
const MAX_SIDE: f32 = 16_384.0;

impl WindowGeometry {
    /// Whether the geometry is plausible enough to restore.
    #[must_use]
    pub fn is_sane(&self) -> bool {
        let side = |v: f32| v.is_finite() && (MIN_SIDE..=MAX_SIDE).contains(&v);
        let coordinate = |v: f32| v.is_finite() && v.abs() <= MAX_SIDE * 4.0;
        side(self.width) && side(self.height) && coordinate(self.x) && coordinate(self.y)
    }
}

impl Settings {
    /// The unfocused-window frame cap to open windows with.
    #[must_use]
    pub fn inactive_frame_interval(&self, gpui_default: Option<Duration>) -> Option<Duration> {
        match self.performance.inactive_frame_interval_ms {
            None => gpui_default,
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(u64::from(
                ms.clamp(*INACTIVE_FRAME_MS.start(), *INACTIVE_FRAME_MS.end()),
            ))),
        }
    }

    /// The saved window geometry, if it is worth restoring.
    #[must_use]
    pub fn window(&self) -> Option<WindowGeometry> {
        self.window.filter(WindowGeometry::is_sane)
    }
}

/// The settings and the file they came from.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    settings: Settings,
    /// False when the file exists but did not parse: never overwrite it.
    writable: bool,
}

impl SettingsStore {
    /// `~/.config/<binary>/settings.toml`, or `None` without a home.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from_path(PathBuf::from(product::BINARY))
            .map(|dirs| dirs.config_dir().join("settings.toml"))
    }

    /// Defaults that are never saved, for a session without a home
    /// directory.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            path: PathBuf::new(),
            settings: Settings::default(),
            writable: false,
        }
    }

    /// Reads the file at `path`. A missing file gives the defaults, and
    /// starts the first run.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let (settings, writable) = match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(settings) => (settings, true),
                Err(err) => {
                    tracing::warn!(
                        "{} does not parse, using defaults and leaving it untouched: {err}",
                        path.display()
                    );
                    (Settings::default(), false)
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => (
                Settings {
                    first_run: Some(FirstRunStep::Welcome),
                    ..Settings::default()
                },
                true,
            ),
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", path.display());
                (Settings::default(), false)
            }
        };
        Self {
            path,
            settings,
            writable,
        }
    }

    /// The current settings.
    #[must_use]
    pub fn get(&self) -> &Settings {
        &self.settings
    }

    /// Changes the settings in memory; call [`SettingsStore::save`] after.
    pub fn update(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the file atomically: a temporary file in the same directory,
    /// flushed to disk, then a rename. Does nothing if the file on disk
    /// did not parse. The file is private (0600), as is a folder created
    /// for it (0700): it lists the library folders and what was read.
    ///
    /// # Errors
    ///
    /// Fails if the directory or the file cannot be written.
    pub fn save(&self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        let text = toml::to_string_pretty(&self.settings).map_err(io::Error::other)?;
        let dir = self.path.parent().unwrap_or(Path::new("."));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let tmp = self.path.with_extension("toml.tmp");
        // A leftover from a crash is replaced, never written through.
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, &self.path)?;
        // The rename itself lasts only once the folder is on disk.
        fs::File::open(dir)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saves under `mask` as the process umask, restoring it after; the
    /// modes asked for must come out whatever the umask lets through.
    fn save_under_umask(mask: u32) {
        use rustix::fs::Mode;
        use std::os::unix::fs::PermissionsExt as _;
        let before = rustix::process::umask(Mode::from_raw_mode(mask));
        let result = std::panic::catch_unwind(|| {
            let dir = tempfile::tempdir().unwrap();
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

            // A stale temporary file from a crash, readable by anyone.
            let path = dir.path().join("made").join("settings.toml");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let tmp = path.with_extension("toml.tmp");
            fs::write(&tmp, "stale").unwrap();
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).unwrap();
            SettingsStore::load(path.clone()).save().unwrap();
            assert_eq!(mode(&path), 0o600, "umask {mask:o}");
            assert!(!tmp.exists());

            let fresh = dir.path().join("new").join("deeper").join("settings.toml");
            SettingsStore::load(fresh.clone()).save().unwrap();
            assert_eq!(mode(&fresh), 0o600, "umask {mask:o}");
            for folder in [fresh.parent().unwrap(), &dir.path().join("new")] {
                assert_eq!(mode(folder), 0o700, "umask {mask:o}: {folder:?}");
            }
        });
        rustix::process::umask(before);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn the_file_and_the_folders_made_for_it_are_private_under_any_umask() {
        // 000 lets everything through; 077 is the usual private one.
        for mask in [0o000, 0o077] {
            save_under_umask(mask);
        }
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        assert_eq!(
            store.get(),
            &Settings {
                first_run: Some(FirstRunStep::Welcome),
                ..Settings::default()
            }
        );
        store.update(|s| {
            s.language = Some("es".into());
            s.library.folders = vec![PathBuf::from("/srv/books")];
            s.reader = ReaderSettings {
                mode: ReadMode::Webtoon,
                rtl: true,
                fit: PageFit::Width,
            };
            s.window = Some(WindowGeometry {
                x: 10.0,
                y: 20.0,
                width: 1200.0,
                height: 800.0,
                maximized: true,
            });
        });
        store.save().unwrap();
        assert_eq!(SettingsStore::load(path).get(), store.get());
    }

    #[test]
    fn only_a_missing_file_starts_the_first_run_and_its_step_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        assert_eq!(store.get().first_run, Some(FirstRunStep::Welcome));
        store.update(|s| s.first_run = Some(FirstRunStep::Tracker));
        store.save().unwrap();
        assert_eq!(
            SettingsStore::load(path.clone()).get().first_run,
            Some(FirstRunStep::Tracker),
            "a restart resumes at the saved step"
        );
        store.update(|s| s.first_run = None);
        store.save().unwrap();
        assert_eq!(SettingsStore::load(path.clone()).get().first_run, None);

        // A file from before the first run existed: the app is set up.
        fs::write(&path, "language = \"en\"\n").unwrap();
        assert_eq!(SettingsStore::load(path).get().first_run, None);
        assert_eq!(SettingsStore::memory().get().first_run, None);
    }

    #[test]
    fn the_sidebar_starts_expanded_and_keeps_its_fold() {
        assert!(
            !Settings::default().sidebar.collapsed,
            "expanded by default"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        // A file from before the setting existed.
        fs::write(&path, "language = \"en\"\n").unwrap();
        let mut store = SettingsStore::load(path.clone());
        assert!(!store.get().sidebar.collapsed);
        store.update(|s| s.sidebar.collapsed = true);
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[sidebar]\ncollapsed = true"), "{saved}");
        assert!(SettingsStore::load(path).get().sidebar.collapsed);
    }

    #[test]
    fn first_run_steps_go_in_order() {
        let mut step = FirstRunStep::default();
        let mut seen = vec![step];
        while let Some(next) = step.next() {
            assert_eq!(next.previous(), Some(step));
            seen.push(next);
            step = next;
        }
        assert_eq!(
            seen,
            [
                FirstRunStep::Welcome,
                FirstRunStep::Folders,
                FirstRunStep::Tracker,
                FirstRunStep::Done
            ]
        );
    }

    #[test]
    fn unknown_keys_are_ignored_and_missing_ones_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(
            &path,
            "future_key = 1\n[scrolling]\nold = true\n[performance]\ninactive_frame_interval_ms = 5\n",
        )
        .unwrap();
        let store = SettingsStore::load(path);
        assert_eq!(store.get().performance.inactive_frame_interval_ms, Some(5));
        assert_eq!(store.get().language, None);
    }

    #[test]
    fn lan_peers_stay_off_unless_the_file_turns_them_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "language = \"en\"\n").unwrap();
        let store = SettingsStore::load(path.clone());
        assert!(!store.get().network.allow_lan);
        assert!(!store.get().network.engine_settings().allow_lan);
        assert_eq!(
            store.get().network.engine_settings(),
            torrent::NetworkSettings::default()
        );

        fs::write(&path, "[network]\nallow_lan = true\n").unwrap();
        let mut store = SettingsStore::load(path.clone());
        let engine = store.get().network.engine_settings();
        assert!(engine.allow_lan);
        assert_eq!(
            engine.listen,
            torrent::Listen::Off,
            "only the LAN switch moves"
        );
        assert!(!engine.dht && !engine.upnp);

        store.update(|s| s.network.allow_lan = false);
        store.save().unwrap();
        assert!(!SettingsStore::load(path).get().network.allow_lan);
    }

    #[test]
    fn the_engine_lives_in_the_downloads_folder() {
        let library = LibrarySettings {
            folders: Vec::new(),
            downloads_folder: Some(PathBuf::from("/srv/books")),
        };
        assert_eq!(
            library.engine_root(),
            Some(PathBuf::from("/srv/books/.engine"))
        );
        let relative = LibrarySettings {
            folders: Vec::new(),
            downloads_folder: Some(PathBuf::from("books")),
        };
        if let Some(root) = relative.engine_root() {
            assert!(root.is_absolute(), "{root:?}");
            assert!(root.ends_with("Manga/.engine"), "{root:?}");
        }
    }

    #[test]
    fn a_stray_tracker_section_parses_and_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "language = \"es\"\n\n[tracker]\nsigned_out = true\n").unwrap();
        let store = SettingsStore::load(path.clone());
        assert_eq!(
            store.get().language.as_deref(),
            Some("es"),
            "the rest of the file is read, not replaced by defaults"
        );
        store.save().unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            !saved.contains("signed_out"),
            "and not written back: {saved}"
        );
    }

    #[test]
    fn a_broken_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "this is = = not toml").unwrap();
        let mut store = SettingsStore::load(path.clone());
        store.update(|s| s.language = Some("en".into()));
        store.save().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "this is = = not toml");
    }

    #[test]
    fn home_sections_keep_their_order_and_new_ones_follow() {
        use HomeSection::{
            Airing, AnimeInProgress, MangaInProgress, RecentlyAdded, Spotlight, ThisWeek, Trending,
        };
        let mut home: HomeSettings =
            toml::from_str("order = [\"recently_added\", \"from_the_future\"]\n").unwrap();
        assert_eq!(
            home.layout(),
            [
                (Spotlight, true),
                (Airing, true),
                (AnimeInProgress, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (RecentlyAdded, true),
                (Trending, true)
            ]
        );
        home.toggle(Spotlight);
        home.shift(RecentlyAdded, -1);
        home.shift(RecentlyAdded, -1);
        let order: Vec<_> = home.layout().into_iter().collect();
        assert_eq!(
            order,
            [
                (Spotlight, false),
                (Airing, true),
                (AnimeInProgress, true),
                (RecentlyAdded, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (Trending, true)
            ]
        );
        home.toggle(Spotlight);
        home.toggle(ThisWeek);
        assert!(home.layout().iter().all(|(_, shown)| *shown));
    }

    #[test]
    fn a_saved_layout_gets_the_new_sections_after_the_spotlight() {
        use HomeSection::{
            Airing, AnimeInProgress, MangaInProgress, RecentlyAdded, Spotlight, ThisWeek, Trending,
        };
        // What an earlier version wrote: the four sections it knew.
        let text = "order = [\"recently_added\", \"spotlight\", \"this_week\", \"trending\"]\n";
        let home: HomeSettings = toml::from_str(text).unwrap();
        assert_eq!(
            home.layout(),
            [
                (RecentlyAdded, true),
                (Spotlight, true),
                (Airing, true),
                (AnimeInProgress, true),
                (MangaInProgress, true),
                (ThisWeek, false),
                (Trending, true)
            ],
            "the user's order kept, the new ones shown, This week hidden"
        );
    }

    #[test]
    fn this_week_starts_hidden_and_shows_with_one_toggle() {
        let mut home = HomeSettings::default();
        let week = |h: &HomeSettings| {
            h.layout()
                .into_iter()
                .find(|(s, _)| *s == HomeSection::ThisWeek)
                .unwrap()
                .1
        };
        assert!(!week(&home));
        home.toggle(HomeSection::ThisWeek);
        assert!(week(&home));
        let back: HomeSettings = toml::from_str(&toml::to_string(&home).unwrap()).unwrap();
        assert!(week(&back), "saved");
        home.toggle(HomeSection::ThisWeek);
        assert!(!week(&home));
        assert_eq!(home, HomeSettings::default());
    }

    #[test]
    fn a_duplicated_hidden_section_shows_again_with_one_toggle() {
        let mut home: HomeSettings =
            toml::from_str("hidden = [\"spotlight\", \"spotlight\"]\n").unwrap();
        assert!(!home.layout()[0].1);
        home.toggle(HomeSection::Spotlight);
        assert!(home.layout()[0].1);
    }

    #[test]
    fn unknown_sections_survive_edits_and_the_file() {
        let text = "order = [\"from_the_future\", \"this_week\"]\nhidden = [\"also_new\"]\n";
        let mut home: HomeSettings = toml::from_str(text).unwrap();
        home.shift(HomeSection::ThisWeek, 1);
        home.toggle(HomeSection::RecentlyAdded);
        let saved = toml::to_string(&home).unwrap();
        let back: HomeSettings = toml::from_str(&saved).unwrap();
        assert_eq!(back.order[0], "from_the_future");
        assert!(back.hidden.contains(&"also_new".to_owned()));
        let shown: Vec<_> = back.layout().into_iter().map(|(_, s)| s).collect();
        assert_eq!(shown, [true, true, true, true, false, false, true]);
    }

    #[test]
    fn the_inactive_frame_cap_defaults_to_gpui() {
        let gpui = Some(Duration::from_micros(33_333));
        let mut settings = Settings::default();
        assert_eq!(settings.inactive_frame_interval(gpui), gpui);
        settings.performance.inactive_frame_interval_ms = Some(0);
        assert_eq!(settings.inactive_frame_interval(gpui), None);
        settings.performance.inactive_frame_interval_ms = Some(8);
        assert_eq!(
            settings.inactive_frame_interval(gpui),
            Some(Duration::from_millis(8))
        );
    }

    #[test]
    fn the_inactive_frame_cap_is_clamped() {
        let cap = |ms| {
            let mut settings = Settings::default();
            settings.performance.inactive_frame_interval_ms = Some(ms);
            settings.inactive_frame_interval(None)
        };
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(cap(1), ms(4));
        assert_eq!(cap(4), ms(4));
        assert_eq!(cap(1000), ms(1000));
        // A huge value would mean an unfocused window never redraws.
        assert_eq!(cap(1001), ms(1000));
        assert_eq!(cap(u32::MAX), ms(1000));
    }

    #[test]
    fn implausible_window_geometry_is_not_restored() {
        let mut settings = Settings {
            window: Some(WindowGeometry {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 800.0,
                maximized: false,
            }),
            ..Settings::default()
        };
        assert_eq!(settings.window(), None);
        settings.window = settings.window.map(|w| WindowGeometry {
            width: f32::NAN,
            ..w
        });
        assert_eq!(settings.window(), None);
        settings.window = settings
            .window
            .map(|w| WindowGeometry { width: 1000.0, ..w });
        assert!(settings.window().is_some());
    }

    #[test]
    fn reading_modes_are_remembered_per_work_through_the_file() {
        use domain::ids::WorkId;
        let (one, two) = (WorkId::from_raw(1), WorkId::from_raw(2));
        let mut reader = ReadingMemory::default();
        reader.set_mode(one, ReadingMode::Webtoon);
        reader.set_mode(two, ReadingMode::Spread);
        reader.set_mode(two, ReadingMode::Single);
        let text = toml::to_string(&reader).unwrap();
        assert!(text.contains("1 = \"webtoon\""), "{text}");
        let back: ReadingMemory = toml::from_str(&text).unwrap();
        assert_eq!(back.mode(one), Some(ReadingMode::Webtoon));
        assert_eq!(
            back.mode(two),
            Some(ReadingMode::Single),
            "a choice is kept"
        );
        assert_eq!(back.mode(WorkId::from_raw(9)), None);
        let unknown: ReadingMemory = toml::from_str("[modes]\n3 = \"sideways\"\n").unwrap();
        assert_eq!(unknown.mode(WorkId::from_raw(3)), None);
    }
}
