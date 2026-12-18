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
    fs, io,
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
    /// Which Home sections show, in which order.
    pub home: HomeSettings,
    /// What the reader remembers.
    pub reader: ReaderSettings,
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
/// work's library id. Works not listed, or listed with a mode this version
/// does not know, open in [`ReadingMode::default`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSettings {
    /// Mode names by work id, both as strings: TOML keys are strings, and
    /// a name from a newer version must not break the file.
    pub modes: std::collections::BTreeMap<String, String>,
}

impl ReaderSettings {
    /// The mode `work` was last read in.
    #[must_use]
    pub fn mode(&self, work: domain::ids::WorkId) -> ReadingMode {
        self.modes
            .get(&work.raw().to_string())
            .and_then(|k| ReadingMode::from_key(k))
            .unwrap_or_default()
    }

    /// Remembers `mode` for `work`. The default is not stored.
    pub fn set_mode(&mut self, work: domain::ids::WorkId, mode: ReadingMode) {
        let key = work.raw().to_string();
        if mode == ReadingMode::default() {
            self.modes.remove(&key);
        } else {
            self.modes.insert(key, mode.key().to_owned());
        }
    }
}

/// A section of Home. The settings file names sections by
/// [`HomeSection::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HomeSection {
    /// The Spotlight carousel.
    Spotlight,
    /// Seven days of episodes from the user's lists.
    ThisWeek,
    /// What is new in the library folders.
    RecentlyAdded,
}

impl HomeSection {
    /// Every section, in the default order.
    pub const ALL: [Self; 3] = [Self::Spotlight, Self::ThisWeek, Self::RecentlyAdded];

    /// The section's name in the settings file.
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Spotlight => "spotlight",
            Self::ThisWeek => "this_week",
            Self::RecentlyAdded => "recently_added",
        }
    }

    /// The section a name in the settings file stands for, if this
    /// version knows it.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// Home's layout, by section name. Sections missing from `order` follow
/// in the default order, so a section added later shows up without a
/// migration; names this version does not know are kept as they are, so
/// a newer version finds its sections where it left them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HomeSettings {
    /// Section names in the order the user put them.
    pub order: Vec<String>,
    /// Names of the sections the user hid.
    pub hidden: Vec<String>,
}

impl HomeSettings {
    /// Every known section once, in display order, with whether it shows.
    #[must_use]
    pub fn layout(&self) -> Vec<(HomeSection, bool)> {
        let mut out: Vec<HomeSection> = Vec::new();
        let saved = self.order.iter().filter_map(|k| HomeSection::from_key(k));
        for s in saved.chain(HomeSection::ALL) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out.into_iter()
            .map(|s| (s, !self.hidden.iter().any(|h| h == s.key())))
            .collect()
    }

    /// Shows a hidden section, or hides a shown one.
    pub fn toggle(&mut self, section: HomeSection) {
        let key = section.key();
        if self.hidden.iter().any(|h| h == key) {
            self.hidden.retain(|h| h != key);
        } else {
            self.hidden.push(key.to_owned());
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

/// The library folders, scanned at start. The settings screen (phase 2)
/// edits them; relative paths are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Absolute paths of the folders.
    pub folders: Vec<PathBuf>,
}

/// Frame pacing. The embedded player will lift the unfocused-window cap
/// while video plays (spike S1, finding 1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Performance {
    /// Minimum frame interval of an unfocused window, in milliseconds.
    /// Absent means GPUI's default (about 30 fps); 0 means no cap.
    pub inactive_frame_interval_ms: Option<u32>,
}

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
            Some(ms) => Some(Duration::from_millis(u64::from(ms))),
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

    /// Reads the file at `path`. A missing file gives the defaults.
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
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Settings::default(), true),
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
    /// then a rename. Does nothing if the file on disk did not parse.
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
        fs::create_dir_all(dir)?;
        let tmp = self.path.with_extension("toml.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.toml");
        let mut store = SettingsStore::load(path.clone());
        assert_eq!(store.get(), &Settings::default());
        store.update(|s| {
            s.language = Some("es".into());
            s.library.folders = vec![PathBuf::from("/srv/books")];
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
        let mut home: HomeSettings =
            toml::from_str("order = [\"recently_added\", \"from_the_future\"]\n").unwrap();
        assert_eq!(
            home.layout(),
            [
                (HomeSection::RecentlyAdded, true),
                (HomeSection::Spotlight, true),
                (HomeSection::ThisWeek, true)
            ]
        );
        home.toggle(HomeSection::Spotlight);
        home.shift(HomeSection::ThisWeek, -1);
        home.shift(HomeSection::RecentlyAdded, -1);
        assert_eq!(
            home.layout(),
            [
                (HomeSection::RecentlyAdded, true),
                (HomeSection::ThisWeek, true),
                (HomeSection::Spotlight, false)
            ]
        );
        home.toggle(HomeSection::Spotlight);
        assert!(home.layout().iter().all(|(_, shown)| *shown));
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
        assert_eq!(
            back.layout(),
            [
                (HomeSection::Spotlight, true),
                (HomeSection::ThisWeek, true),
                (HomeSection::RecentlyAdded, false)
            ]
        );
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
        let mut reader = ReaderSettings::default();
        reader.set_mode(one, ReadingMode::Webtoon);
        reader.set_mode(two, ReadingMode::Spread);
        reader.set_mode(two, ReadingMode::Single);
        let text = toml::to_string(&reader).unwrap();
        assert!(text.contains("1 = \"webtoon\""), "{text}");
        let back: ReaderSettings = toml::from_str(&text).unwrap();
        assert_eq!(back.mode(one), ReadingMode::Webtoon);
        assert_eq!(back.mode(two), ReadingMode::Single);
        assert_eq!(back.modes.len(), 1, "the default is not stored");
        let unknown: ReaderSettings = toml::from_str("[modes]\n3 = \"sideways\"\n").unwrap();
        assert_eq!(unknown.mode(WorkId::from_raw(3)), ReadingMode::Single);
    }
}
