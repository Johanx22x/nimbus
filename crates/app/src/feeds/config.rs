// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The feeds file: `feeds.toml` in the config directory (ADR 0018).
//!
//! Its own file, apart from `settings.toml`, so settings can be shared
//! without the feeds. Readable by the user only (0600; its folder 0700
//! when this module creates it), written to a temporary file and renamed.
//!
//! A file that does not parse, was written by a newer version, or holds
//! a feed that fails the checks is never overwritten: the feeds that pass
//! still load, and [`FeedsStore::state`] says what is wrong so the Feeds
//! screen can tell the user, who fixes the file by hand. Nothing in this
//! module, or anywhere in the app, adds a feed the user did not add
//! (ADR 0004).

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use domain::product;
use serde::{Deserialize, Serialize};

use super::template::{Placeholder, TemplateError, Transport, UrlTemplate};

/// The file's format version this build writes and reads.
pub const VERSION: u32 = 1;

/// Most feeds a file may hold.
pub const MAX_FEEDS: usize = 100;

/// Longest feed name kept, in characters.
pub const MAX_NAME: usize = 80;

/// Most Torznab categories a feed may pick.
pub const MAX_CATEGORIES: usize = 64;

/// The file holds the user's indexer addresses: only its owner may read it.
const FILE_MODE: u32 = 0o600;
/// See [`FILE_MODE`].
const DIR_MODE: u32 = 0o700;

/// A feed's id: random when the feed is added, then stable. It keys the
/// feed's item in the keyring and the downloads made from it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FeedId(String);

impl FeedId {
    /// Longest id accepted, in bytes.
    pub const MAX_LEN: usize = 64;

    /// A new random id: `f-` and 32 hex digits.
    ///
    /// # Errors
    ///
    /// When the operating system's random source fails.
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)?;
        let mut id = String::from("f-");
        for b in bytes {
            for nibble in [b >> 4, b & 0xf] {
                id.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
            }
        }
        Ok(Self(id))
    }

    /// Checks an id read from the file: 1 to [`Self::MAX_LEN`] characters
    /// of `a-z`, `0-9` and `-`.
    ///
    /// # Errors
    ///
    /// [`FeedError::BadId`] otherwise.
    pub fn parse(raw: &str) -> Result<Self, FeedError> {
        let valid = !raw.is_empty()
            && raw.len() <= Self::MAX_LEN
            && raw
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(FeedError::BadId)
        }
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FeedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a feed answers in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedKind {
    /// RSS 2.0.
    Rss,
    /// Atom 1.0.
    Atom,
    /// Torznab: RSS 2.0 with torrent attributes and a `t=caps` endpoint.
    Torznab,
}

/// What a feed is searched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedMedia {
    /// Manga volumes and chapters.
    Manga,
    /// Anime episodes (from M3 on).
    Anime,
}

/// A feed as the user edits it, before the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedDraft {
    /// The user's label for it.
    pub name: String,
    /// Its answer format.
    pub kind: FeedKind,
    /// The URL template.
    pub url: String,
    /// Torznab category ids, picked from the indexer's answer.
    pub categories: Vec<u32>,
    /// Whether searches use it.
    pub enabled: bool,
    /// What it is searched for.
    pub media: Vec<FeedMedia>,
}

/// A checked feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    id: FeedId,
    name: String,
    kind: FeedKind,
    url: UrlTemplate,
    categories: Vec<u32>,
    enabled: bool,
    media: Vec<FeedMedia>,
}

impl Feed {
    /// Checks `draft` as the feed `id`.
    ///
    /// # Errors
    ///
    /// The first [`FeedError`] found.
    pub fn new(id: FeedId, draft: FeedDraft) -> Result<Self, FeedError> {
        // Shown as plain text on one line, like the tracker's titles.
        let name = tracker::text::label(&draft.name, MAX_NAME);
        if name.is_empty() {
            return Err(FeedError::NoName);
        }
        let url = UrlTemplate::parse(&draft.url).map_err(FeedError::Url)?;
        let torznab = draft.kind == FeedKind::Torznab;
        if !torznab && (url.uses(Placeholder::Category) || !draft.categories.is_empty()) {
            return Err(FeedError::CategoriesNeedTorznab);
        }
        if draft.categories.len() > MAX_CATEGORIES {
            return Err(FeedError::TooManyCategories);
        }
        let mut categories = draft.categories;
        categories.sort_unstable();
        categories.dedup();
        let mut media = Vec::new();
        for m in draft.media {
            if !media.contains(&m) {
                media.push(m);
            }
        }
        if media.is_empty() {
            return Err(FeedError::NoMedia);
        }
        Ok(Self {
            id,
            name,
            kind: draft.kind,
            url,
            categories,
            enabled: draft.enabled,
            media,
        })
    }

    /// Its id.
    #[must_use]
    pub fn id(&self) -> &FeedId {
        &self.id
    }

    /// The user's label, safe to show on one line.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its answer format.
    #[must_use]
    pub fn kind(&self) -> FeedKind {
        self.kind
    }

    /// The URL template. It never holds a key, so it is safe to show.
    #[must_use]
    pub fn url(&self) -> &UrlTemplate {
        &self.url
    }

    /// Whether requests go over plain HTTP on the local network, which
    /// the feed editor warns about.
    #[must_use]
    pub fn plain_http(&self) -> bool {
        self.url.transport() == Transport::LocalHttp
    }

    /// Whether the template asks for a key.
    #[must_use]
    pub fn needs_key(&self) -> bool {
        self.url.uses(Placeholder::ApiKey)
    }

    /// Torznab category ids, sorted.
    #[must_use]
    pub fn categories(&self) -> &[u32] {
        &self.categories
    }

    /// Whether searches use it.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// What it is searched for.
    #[must_use]
    pub fn media(&self) -> &[FeedMedia] {
        &self.media
    }

    /// The feed as a draft, to edit.
    #[must_use]
    pub fn draft(&self) -> FeedDraft {
        FeedDraft {
            name: self.name.clone(),
            kind: self.kind,
            url: self.url.as_str().to_owned(),
            categories: self.categories.clone(),
            enabled: self.enabled,
            media: self.media.clone(),
        }
    }
}

/// Why a feed is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedError {
    /// The id is not one this app writes.
    BadId,
    /// Two feeds have the same id.
    DuplicateId,
    /// The name is empty once cleaned.
    NoName,
    /// The URL template is refused.
    Url(TemplateError),
    /// Categories, or `{category}`, on a feed that is not Torznab.
    CategoriesNeedTorznab,
    /// More than [`MAX_CATEGORIES`] categories.
    TooManyCategories,
    /// Searched for nothing.
    NoMedia,
    /// More than [`MAX_FEEDS`] feeds.
    TooManyFeeds,
    /// No feed has this id.
    NotFound,
    /// The file on disk cannot be overwritten; see [`FileState`].
    ReadOnly,
    /// The random source failed while making an id.
    NoRandom,
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadId => f.write_str("the feed id is not valid"),
            Self::DuplicateId => f.write_str("two feeds have the same id"),
            Self::NoName => f.write_str("the feed needs a name"),
            Self::Url(e) => e.fmt(f),
            Self::CategoriesNeedTorznab => {
                f.write_str("categories and {category} are for Torznab feeds only")
            }
            Self::TooManyCategories => write!(f, "at most {MAX_CATEGORIES} categories"),
            Self::NoMedia => f.write_str("pick what the feed is searched for"),
            Self::TooManyFeeds => write!(f, "at most {MAX_FEEDS} feeds"),
            Self::NotFound => f.write_str("no such feed"),
            Self::ReadOnly => {
                f.write_str("the feeds file has problems; fix it by hand before editing feeds")
            }
            Self::NoRandom => f.write_str("the system's random source failed"),
        }
    }
}

impl std::error::Error for FeedError {}

/// What was found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    /// No file yet: there are no feeds, and the first save creates it.
    Missing,
    /// Read, and every feed passed the checks.
    Ok,
    /// Not readable, or not TOML of the expected shape: no feeds load.
    Unreadable(String),
    /// Written by a newer version, with this format version: no feeds
    /// load.
    TooNew(u32),
    /// Read, but these feeds, by position in the file (from 0) and with
    /// the reason, failed the checks. The others load.
    Invalid(Vec<(usize, String)>),
}

impl FileState {
    /// Whether the file may be written: only when nothing on disk would
    /// be lost.
    #[must_use]
    pub fn writable(&self) -> bool {
        matches!(self, Self::Missing | Self::Ok)
    }
}

/// The file's shape.
#[derive(Debug, Serialize, Deserialize)]
struct FileRepr {
    version: u32,
    #[serde(default, rename = "feed")]
    feeds: Vec<FeedRepr>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FeedRepr {
    id: String,
    name: String,
    kind: FeedKind,
    url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    categories: Vec<u32>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default = "manga")]
    media: Vec<FeedMedia>,
}

fn yes() -> bool {
    true
}

fn manga() -> Vec<FeedMedia> {
    vec![FeedMedia::Manga]
}

impl From<&Feed> for FeedRepr {
    fn from(f: &Feed) -> Self {
        Self {
            id: f.id.0.clone(),
            name: f.name.clone(),
            kind: f.kind,
            url: f.url.as_str().to_owned(),
            categories: f.categories.clone(),
            enabled: f.enabled,
            media: f.media.clone(),
        }
    }
}

/// The feeds and the file they came from.
#[derive(Debug)]
pub struct FeedsStore {
    path: PathBuf,
    feeds: Vec<Feed>,
    state: FileState,
}

impl FeedsStore {
    /// `~/.config/<binary>/feeds.toml`, or `None` without a home.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from_path(PathBuf::from(product::BINARY))
            .map(|dirs| dirs.config_dir().join("feeds.toml"))
    }

    /// No feeds and no file, for a session without a home directory.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            path: PathBuf::new(),
            feeds: Vec::new(),
            state: FileState::Unreadable("no config directory".into()),
        }
    }

    /// Reads the file at `path`, and makes it private if an older run or
    /// the user left it readable by others.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let (feeds, state) = match fs::read_to_string(&path) {
            Ok(text) => {
                tighten(&path);
                parse(&text)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Vec::new(), FileState::Missing),
            Err(e) => (Vec::new(), FileState::Unreadable(e.to_string())),
        };
        if !state.writable() {
            tracing::warn!(
                "{} has problems; using what loads and leaving it untouched: {state:?}",
                path.display()
            );
        }
        Self { path, feeds, state }
    }

    /// What was found on disk.
    #[must_use]
    pub fn state(&self) -> &FileState {
        &self.state
    }

    /// The file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every feed, in the file's order.
    #[must_use]
    pub fn feeds(&self) -> &[Feed] {
        &self.feeds
    }

    /// The feed `id`.
    #[must_use]
    pub fn feed(&self, id: &FeedId) -> Option<&Feed> {
        self.feeds.iter().find(|f| &f.id == id)
    }

    fn check_writable(&self) -> Result<(), FeedError> {
        if self.state.writable() {
            Ok(())
        } else {
            Err(FeedError::ReadOnly)
        }
    }

    /// Adds a feed with a new random id, in memory; call
    /// [`FeedsStore::save`] after.
    ///
    /// # Errors
    ///
    /// [`FeedError::ReadOnly`], [`FeedError::TooManyFeeds`], or the
    /// draft's own errors.
    pub fn add(&mut self, draft: FeedDraft) -> Result<FeedId, FeedError> {
        self.check_writable()?;
        if self.feeds.len() >= MAX_FEEDS {
            return Err(FeedError::TooManyFeeds);
        }
        let id = loop {
            let id = FeedId::random().map_err(|_| FeedError::NoRandom)?;
            if self.feed(&id).is_none() {
                break id;
            }
        };
        self.feeds.push(Feed::new(id.clone(), draft)?);
        Ok(id)
    }

    /// Replaces the feed `id` with `draft`, keeping its id and place.
    ///
    /// # Errors
    ///
    /// [`FeedError::ReadOnly`], [`FeedError::NotFound`], or the draft's
    /// own errors.
    pub fn update(&mut self, id: &FeedId, draft: FeedDraft) -> Result<(), FeedError> {
        self.check_writable()?;
        let at = self
            .feeds
            .iter()
            .position(|f| &f.id == id)
            .ok_or(FeedError::NotFound)?;
        self.feeds[at] = Feed::new(id.clone(), draft)?;
        Ok(())
    }

    /// Removes the feed `id` in memory. Its key is the caller's to delete:
    /// see [`super::delete_feed`], which does both.
    ///
    /// # Errors
    ///
    /// [`FeedError::ReadOnly`] or [`FeedError::NotFound`].
    pub fn remove(&mut self, id: &FeedId) -> Result<Feed, FeedError> {
        self.check_writable()?;
        let at = self
            .feeds
            .iter()
            .position(|f| &f.id == id)
            .ok_or(FeedError::NotFound)?;
        Ok(self.feeds.remove(at))
    }

    /// Writes the file: mode 0600, to a temporary file in the same folder,
    /// synced, then renamed over the old one.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::PermissionDenied`] if the file on disk must not be
    /// overwritten ([`FileState::writable`]); otherwise the write's own
    /// error.
    pub fn save(&mut self) -> io::Result<()> {
        if !self.state.writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the feeds file has problems and is left untouched",
            ));
        }
        let repr = FileRepr {
            version: VERSION,
            feeds: self.feeds.iter().map(FeedRepr::from).collect(),
        };
        let text = toml::to_string_pretty(&repr).map_err(io::Error::other)?;
        write_private(&self.path, &text)?;
        self.state = FileState::Ok;
        Ok(())
    }
}

fn parse(text: &str) -> (Vec<Feed>, FileState) {
    // The version first, so a newer file whose feeds this build cannot
    // read is reported as newer, not as broken.
    #[derive(Deserialize)]
    struct Version {
        version: Option<u32>,
    }
    match toml::from_str::<Version>(text) {
        Ok(Version { version: Some(v) }) if v > VERSION => {
            return (Vec::new(), FileState::TooNew(v));
        }
        Ok(Version { version: None }) => {
            return (
                Vec::new(),
                FileState::Unreadable("the file has no version".into()),
            );
        }
        Ok(_) => {}
        Err(e) => return (Vec::new(), FileState::Unreadable(e.message().to_owned())),
    }
    let repr: FileRepr = match toml::from_str(text) {
        Ok(r) => r,
        Err(e) => return (Vec::new(), FileState::Unreadable(e.message().to_owned())),
    };
    let mut feeds: Vec<Feed> = Vec::new();
    let mut problems = Vec::new();
    for (at, raw) in repr.feeds.into_iter().enumerate() {
        let checked = FeedId::parse(&raw.id).and_then(|id| {
            if feeds.iter().any(|f| f.id == id) {
                return Err(FeedError::DuplicateId);
            }
            if feeds.len() >= MAX_FEEDS {
                return Err(FeedError::TooManyFeeds);
            }
            Feed::new(
                id,
                FeedDraft {
                    name: raw.name,
                    kind: raw.kind,
                    url: raw.url,
                    categories: raw.categories,
                    enabled: raw.enabled,
                    media: raw.media,
                },
            )
        });
        match checked {
            Ok(feed) => feeds.push(feed),
            Err(e) => problems.push((at, e.to_string())),
        }
    }
    let state = if problems.is_empty() {
        FileState::Ok
    } else {
        FileState::Invalid(problems)
    };
    (feeds, state)
}

/// Sets an existing file to [`FILE_MODE`]; a failure is only logged, as
/// the next save writes a private file anyway.
fn tighten(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let open = fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o777 != FILE_MODE);
    if open && let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(FILE_MODE)) {
        tracing::warn!("cannot make {} private: {e}", path.display());
    }
}

/// Writes `text` to `path` through a private temporary file and a rename,
/// creating the folder with [`DIR_MODE`] if it is missing.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no folder for the file"))?;
    if !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(DIR_MODE)
            .create(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&tmp)?;
    // A temporary file left by an earlier run keeps its old mode.
    file.set_permissions(fs::Permissions::from_mode(FILE_MODE))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn draft(name: &str, url: &str) -> FeedDraft {
        FeedDraft {
            name: name.into(),
            kind: FeedKind::Rss,
            url: url.into(),
            categories: Vec::new(),
            enabled: true,
            media: vec![FeedMedia::Manga],
        }
    }

    fn torznab() -> FeedDraft {
        FeedDraft {
            kind: FeedKind::Torznab,
            categories: vec![4321, 1234, 1234],
            ..draft(
                "My indexer",
                "https://indexer.example/api?t=book&q={query}&cat={category}&apikey={apikey}",
            )
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn feeds_round_trip_through_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("config").join("teno");
        let path = folder.join("feeds.toml");
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Missing);
        assert!(store.feeds().is_empty(), "no feed the user did not add");
        let a = store.add(torznab()).unwrap();
        let b = store
            .add(FeedDraft {
                enabled: false,
                kind: FeedKind::Atom,
                ..draft("Local proxy", "http://127.0.0.1:9696/feed?q={query}")
            })
            .unwrap();
        assert_ne!(a, b);
        assert!(a.as_str().starts_with("f-") && a.as_str().len() == 34);
        store.save().unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&folder), 0o700);
        assert!(!path.with_extension("toml.tmp").exists());

        let back = FeedsStore::load(path.clone());
        assert_eq!(back.state(), &FileState::Ok);
        assert_eq!(back.feeds(), store.feeds());
        let first = back.feed(&a).unwrap();
        assert_eq!(first.categories(), [1234, 4321], "sorted, once each");
        assert!(first.needs_key());
        assert!(!first.plain_http());
        assert!(back.feed(&b).unwrap().plain_http(), "the editor warns");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("version = 1\n"), "{text}");
        assert!(text.contains("[[feed]]"), "{text}");
    }

    #[test]
    fn edits_keep_the_id_and_removal_drops_the_feed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let mut store = FeedsStore::load(path.clone());
        let a = store.add(torznab()).unwrap();
        let b = store
            .add(draft("Second", "https://feeds.example/rss"))
            .unwrap();
        let mut edit = store.feed(&a).unwrap().draft();
        edit.name = "Renamed".into();
        store.update(&a, edit).unwrap();
        assert_eq!(store.feeds()[0].name(), "Renamed");
        assert_eq!(store.feeds()[0].id(), &a, "same id, same place");
        assert_eq!(store.remove(&b).unwrap().name(), "Second");
        assert_eq!(store.remove(&b).unwrap_err(), FeedError::NotFound);
        store.save().unwrap();
        let back = FeedsStore::load(path);
        assert_eq!(back.feeds().len(), 1);
        assert_eq!(back.feeds()[0].name(), "Renamed");
    }

    #[test]
    fn a_broken_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        for text in [
            "this is = = not toml",
            "[[feed]]\nid = \"f-1\"\n",
            "version = 1\n[[feed]]\nid = \"f-1\"\nkind = \"gopher\"\n",
        ] {
            fs::write(&path, text).unwrap();
            let mut store = FeedsStore::load(path.clone());
            assert!(
                matches!(store.state(), FileState::Unreadable(_)),
                "{text}: {:?}",
                store.state()
            );
            assert_eq!(
                store.add(draft("New", "https://feeds.example/rss")),
                Err(FeedError::ReadOnly)
            );
            assert!(store.save().is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_newer_file_is_reported_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let text = "version = 2\n[[feed]]\nshape = \"from the future\"\n";
        fs::write(&path, text).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::TooNew(2));
        assert!(store.save().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_bad_feed_is_reported_the_others_load_and_the_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let text = "\
version = 1

[[feed]]
id = \"f-good\"
name = \"Good\"
kind = \"rss\"
url = \"https://feeds.example/rss?q={query}\"

[[feed]]
id = \"f-bad\"
name = \"Bad\"
kind = \"rss\"
url = \"https://feeds.example/rss?q={title}\"

[[feed]]
id = \"f-good\"
name = \"Twin\"
kind = \"atom\"
url = \"https://feeds.example/atom\"

[[feed]]
id = \"f-cat\"
name = \"Cat\"
kind = \"rss\"
url = \"https://feeds.example/rss?cat={category}\"
";
        fs::write(&path, text).unwrap();
        let mut store = FeedsStore::load(path.clone());
        let FileState::Invalid(problems) = store.state() else {
            panic!("{:?}", store.state());
        };
        let at: Vec<usize> = problems.iter().map(|p| p.0).collect();
        assert_eq!(at, [1, 2, 3]);
        assert!(problems[0].1.contains("{title}"), "{problems:?}");
        assert_eq!(store.feeds().len(), 1);
        assert_eq!(store.feeds()[0].name(), "Good");
        assert!(store.feeds()[0].enabled(), "enabled by default");
        assert_eq!(store.feeds()[0].media(), [FeedMedia::Manga]);
        assert!(store.save().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_file_left_open_to_others_is_made_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        fs::write(&path, "version = 1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let stale = path.with_extension("toml.tmp");
        fs::write(&stale, "old").unwrap();
        fs::set_permissions(&stale, fs::Permissions::from_mode(0o644)).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Ok);
        assert_eq!(mode(&path), 0o600);
        store
            .add(draft("New", "https://feeds.example/rss"))
            .unwrap();
        store.save().unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(!stale.exists(), "the stale temporary file was reused");
    }

    #[test]
    fn drafts_are_checked() {
        let id = FeedId::parse("f-1").unwrap();
        let check = |d: FeedDraft| Feed::new(id.clone(), d).unwrap_err();
        assert_eq!(
            check(draft(" \u{202e} ", "https://feeds.example/rss")),
            FeedError::NoName
        );
        assert!(matches!(
            check(draft("A", "http://feeds.example/rss")),
            FeedError::Url(TemplateError::PlainHttpToPublicHost)
        ));
        assert_eq!(
            check(FeedDraft {
                categories: vec![1],
                ..draft("A", "https://feeds.example/rss")
            }),
            FeedError::CategoriesNeedTorznab
        );
        assert_eq!(
            check(FeedDraft {
                categories: (0..=64).collect(),
                ..torznab()
            }),
            FeedError::TooManyCategories
        );
        assert_eq!(
            check(FeedDraft {
                media: Vec::new(),
                ..torznab()
            }),
            FeedError::NoMedia
        );
        let long = Feed::new(
            id.clone(),
            draft(&"n".repeat(500), "https://feeds.example/rss"),
        );
        assert_eq!(long.unwrap().name().chars().count(), MAX_NAME);
        for bad in ["", "F-1", "f_1", &"f".repeat(65)] {
            assert_eq!(FeedId::parse(bad), Err(FeedError::BadId), "{bad}");
        }
    }

    #[test]
    fn a_store_without_a_home_never_writes() {
        let mut store = FeedsStore::memory();
        assert!(!store.state().writable());
        assert!(store.save().is_err());
    }
}
