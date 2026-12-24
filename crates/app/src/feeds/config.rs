// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The feeds file: `feeds.toml` in the config directory (ADR 0018).
//!
//! Its own file, apart from `settings.toml`, so settings can be shared
//! without the feeds. Readable by the user only (0600; its folder 0700
//! when this module creates it), written to a new temporary file with a
//! random name (never following a link there), synced, and renamed over
//! the old one, then the folder is synced.
//!
//! Saving never overwrites what it did not read: if the file changed
//! since it was loaded (size, modification time or content hash), the
//! save is refused with [`SaveError::ChangedOnDisk`] and the caller loads
//! it again and redoes the edit. Fields this build does not know, in the
//! file or in a feed, are kept as they are, so an older or newer build
//! writing the file loses nothing of the other's.
//!
//! Each feed says what it is searched for, `media`: manga, anime or
//! both. Files from before M3 have no such field; their feeds read as
//! manga, as they were used, and the field is written on the next save.
//! A media value this build does not know is kept and written back.
//!
//! A file that does not parse, was written by a newer version, or holds
//! a feed that fails the checks is never overwritten: the feeds that pass
//! still load, and [`FeedsStore::state`] says what is wrong so the Feeds
//! screen can tell the user, who fixes the file by hand. Nothing in this
//! module, or anywhere in the app, adds a feed the user did not add
//! (ADR 0004).

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use domain::product;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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

/// What a feed is searched for. In the file by [`FeedMedia::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeedMedia {
    /// Manga volumes and chapters.
    Manga,
    /// Anime episodes (from M3 on).
    Anime,
}

impl FeedMedia {
    /// Both, in the order the editor and the rows show them.
    pub const ALL: [Self; 2] = [Self::Manga, Self::Anime];

    /// Its name in the file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manga => "manga",
            Self::Anime => "anime",
        }
    }

    /// The media named `name` in the file, if this build knows it.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == name)
    }

    /// The feeds a search for a work of `kind` uses.
    #[must_use]
    pub const fn of(kind: domain::library::MediaKind) -> Self {
        match kind {
            domain::library::MediaKind::Manga => Self::Manga,
            domain::library::MediaKind::Anime => Self::Anime,
        }
    }

    /// The work kind it is searched for, for its badge.
    #[must_use]
    pub const fn kind(self) -> domain::library::MediaKind {
        match self {
            Self::Manga => domain::library::MediaKind::Manga,
            Self::Anime => domain::library::MediaKind::Anime,
        }
    }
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
        // Once each, in the order of `FeedMedia::ALL`.
        let media: Vec<FeedMedia> = FeedMedia::ALL
            .into_iter()
            .filter(|m| draft.media.contains(m))
            .collect();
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

    /// Whether searches for `media` may use it: it is enabled and
    /// searched for `media`.
    #[must_use]
    pub fn serves(&self, media: FeedMedia) -> bool {
        self.enabled && self.media.contains(&media)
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

/// The file's shape. `extra` keeps what this build does not know.
#[derive(Debug, Serialize, Deserialize)]
struct FileRepr {
    version: u32,
    #[serde(default, rename = "feed")]
    feeds: Vec<FeedRepr>,
    #[serde(flatten)]
    extra: toml::Table,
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
    /// Names, not [`FeedMedia`], so a value from a newer build fails
    /// nothing and is written back as it was. Missing in files from
    /// before M3: those feeds were searched for manga only.
    #[serde(default = "manga")]
    media: Vec<String>,
    #[serde(flatten)]
    extra: toml::Table,
}

/// What a feed in the file holds that this build does not know: other
/// fields, and media values of a newer build. Written back on save.
#[derive(Debug, Clone, Default)]
struct Unknown {
    fields: toml::Table,
    media: Vec<String>,
}

impl Unknown {
    fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.media.is_empty()
    }
}

fn yes() -> bool {
    true
}

fn manga() -> Vec<String> {
    vec![FeedMedia::Manga.as_str().to_owned()]
}

impl FeedRepr {
    fn new(f: &Feed, unknown: Unknown) -> Self {
        let mut media: Vec<String> = f.media.iter().map(|m| m.as_str().to_owned()).collect();
        media.extend(unknown.media);
        Self {
            id: f.id.0.clone(),
            name: f.name.clone(),
            kind: f.kind,
            url: f.url.as_str().to_owned(),
            categories: f.categories.clone(),
            enabled: f.enabled,
            media,
            extra: unknown.fields,
        }
    }
}

/// Why [`FeedsStore::save`] did not write the file.
#[derive(Debug)]
pub enum SaveError {
    /// The file on disk must not be overwritten ([`FileState::writable`]).
    ReadOnly,
    /// The file changed on disk since it was loaded (another window, the
    /// user, another build). Nothing was written: load the file again and
    /// redo the edit, so neither change is lost.
    ChangedOnDisk,
    /// Writing failed; the old file is untouched.
    Io(io::Error),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => f.write_str("the feeds file has problems and is left untouched"),
            Self::ChangedOnDisk => {
                f.write_str("the feeds file changed since it was read; it was left as it is")
            }
            Self::Io(e) => write!(f, "the feeds file could not be written: {e}"),
        }
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// What the file on disk was when it was last read or written: a save
/// goes ahead only if it still is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    hash: [u8; 32],
}

/// The feeds and the file they came from.
#[derive(Debug, Clone)]
pub struct FeedsStore {
    path: PathBuf,
    feeds: Vec<Feed>,
    state: FileState,
    /// The file as loaded or last saved; `None` when there was none.
    stamp: Option<Stamp>,
    /// Fields of the file this build does not know.
    extra: toml::Table,
    /// What each feed holds that this build does not know, by id.
    feed_extra: HashMap<FeedId, Unknown>,
}

impl FeedsStore {
    /// `~/.config/<binary>/feeds.toml`, or `None` without a home.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        platform::dirs::AppDirs::new(product::BINARY, product::NAME)
            .map(|dirs| dirs.config.join("feeds.toml"))
    }

    /// No feeds and no file, for a session without a home directory.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            path: PathBuf::new(),
            feeds: Vec::new(),
            state: FileState::Unreadable("no config directory".into()),
            stamp: None,
            extra: toml::Table::new(),
            feed_extra: HashMap::new(),
        }
    }

    /// Reads the file at `path`, and makes it private if an older run or
    /// the user left it readable by others.
    #[must_use]
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            ..Self::memory()
        };
        store.state = match read_stamped(&store.path) {
            Ok(None) => FileState::Missing,
            Ok(Some((bytes, stamp))) => {
                tighten(&store.path);
                store.stamp = Some(stamp);
                match String::from_utf8(bytes) {
                    Ok(text) => {
                        let parsed = parse(&text);
                        store.feeds = parsed.feeds;
                        store.extra = parsed.extra;
                        store.feed_extra = parsed.feed_extra;
                        parsed.state
                    }
                    Err(_) => FileState::Unreadable("the file is not UTF-8 text".into()),
                }
            }
            Err(e) => FileState::Unreadable(e.to_string()),
        };
        if !store.state.writable() {
            tracing::warn!(
                "{} has problems; using what loads and leaving it untouched: {:?}",
                store.path.display(),
                store.state
            );
        }
        store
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
        self.feed_extra.remove(id);
        Ok(self.feeds.remove(at))
    }

    /// Writes the file: mode 0600, to a new temporary file in the same
    /// folder, synced, then renamed over the old one, and the folder
    /// synced. Just before the rename the file on disk is read again: if
    /// it is no longer the one loaded (or last saved), nothing is written.
    ///
    /// # Errors
    ///
    /// [`SaveError::ReadOnly`] if the file on disk must not be overwritten
    /// ([`FileState::writable`]), [`SaveError::ChangedOnDisk`] if it
    /// changed since it was read, otherwise the write's own error.
    pub fn save(&mut self) -> Result<(), SaveError> {
        if !self.state.writable() {
            return Err(SaveError::ReadOnly);
        }
        let repr = FileRepr {
            version: VERSION,
            feeds: self
                .feeds
                .iter()
                .map(|f| FeedRepr::new(f, self.feed_extra.get(&f.id).cloned().unwrap_or_default()))
                .collect(),
            extra: self.extra.clone(),
        };
        let text = toml::to_string_pretty(&repr).map_err(io::Error::other)?;
        let tmp = temp_path(&self.path)?;
        let stamp = replace_file(&self.path, &tmp, text.as_bytes(), self.stamp.as_ref())?;
        self.stamp = Some(stamp);
        self.state = FileState::Ok;
        Ok(())
    }
}

/// What [`parse`] found.
struct Parsed {
    feeds: Vec<Feed>,
    state: FileState,
    extra: toml::Table,
    feed_extra: HashMap<FeedId, Unknown>,
}

impl Parsed {
    fn failed(state: FileState) -> Self {
        Self {
            feeds: Vec::new(),
            state,
            extra: toml::Table::new(),
            feed_extra: HashMap::new(),
        }
    }
}

fn parse(text: &str) -> Parsed {
    // The version first, so a newer file whose feeds this build cannot
    // read is reported as newer, not as broken.
    #[derive(Deserialize)]
    struct Version {
        version: Option<u32>,
    }
    match toml::from_str::<Version>(text) {
        Ok(Version { version: Some(v) }) if v > VERSION => {
            return Parsed::failed(FileState::TooNew(v));
        }
        Ok(Version { version: None }) => {
            return Parsed::failed(FileState::Unreadable("the file has no version".into()));
        }
        Ok(_) => {}
        Err(e) => return Parsed::failed(FileState::Unreadable(e.message().to_owned())),
    }
    let repr: FileRepr = match toml::from_str(text) {
        Ok(r) => r,
        Err(e) => return Parsed::failed(FileState::Unreadable(e.message().to_owned())),
    };
    let mut feeds: Vec<Feed> = Vec::new();
    let mut feed_extra = HashMap::new();
    let mut problems = Vec::new();
    for (at, raw) in repr.feeds.into_iter().enumerate() {
        let (media, unknown_media): (Vec<String>, Vec<String>) = raw
            .media
            .into_iter()
            .partition(|m| FeedMedia::parse(m).is_some());
        let unknown = Unknown {
            fields: raw.extra,
            media: unknown_media,
        };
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
                    media: media.iter().filter_map(|m| FeedMedia::parse(m)).collect(),
                },
            )
        });
        match checked {
            Ok(feed) => {
                if !unknown.is_empty() {
                    feed_extra.insert(feed.id.clone(), unknown);
                }
                feeds.push(feed);
            }
            Err(e) => problems.push((at, e.to_string())),
        }
    }
    let state = if problems.is_empty() {
        FileState::Ok
    } else {
        FileState::Invalid(problems)
    };
    Parsed {
        feeds,
        state,
        extra: repr.extra,
        feed_extra,
    }
}

/// Sets an existing file to [`FILE_MODE`]; a failure is only logged, as
/// the next save writes a private file anyway.
fn tighten(path: &Path) {
    let open = fs::metadata(path)
        .is_ok_and(|m| platform::fs::mode(&m).is_some_and(|mode| mode & 0o777 != FILE_MODE));
    if open && let Err(e) = platform::fs::set_mode(path, FILE_MODE) {
        tracing::warn!("cannot make {} private: {e}", path.display());
    }
}

/// The file's bytes and [`Stamp`], `None` if there is no file. The
/// stamp's time and size come from the same open file as the bytes.
fn read_stamped(path: &Path) -> io::Result<Option<(Vec<u8>, Stamp)>> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let stamp = Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        hash: Sha256::digest(&bytes).into(),
    };
    Ok(Some((bytes, stamp)))
}

/// A temporary name next to `path`, random so that nothing can be put
/// there in advance: `.feeds.toml.<16 hex digits>.tmp`.
fn temp_path(path: &Path) -> io::Result<PathBuf> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let suffix = u64::from_be_bytes(bytes);
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut tmp = std::ffi::OsString::from(".");
    tmp.push(name);
    tmp.push(format!(".{suffix:016x}.tmp"));
    Ok(path.with_file_name(tmp))
}

/// Writes `bytes` to `path` through `tmp`, a new private file, and a
/// rename, creating the folder with [`DIR_MODE`] if it is missing. The
/// rename happens only if the file at `path` still has the stamp
/// `expected` (or is still missing, for `None`). Returns the new stamp.
fn replace_file(
    path: &Path,
    tmp: &Path,
    bytes: &[u8],
    expected: Option<&Stamp>,
) -> Result<Stamp, SaveError> {
    use platform::fs::{DirBuilderExt, OpenOptionsExt};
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
    // O_EXCL: fails on anything already there, a link included, so the
    // write can never land in a file someone else chose.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // On Windows, `create_new` alone fails on a link already there.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        rustix::fs::OFlags::NOFOLLOW.bits().cast_signed(),
    );
    let mut file = options.mode(FILE_MODE).open(tmp)?;
    let written = (|| -> Result<Stamp, SaveError> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let current = read_stamped(path)?.map(|(_, stamp)| stamp);
        if current.as_ref() != expected {
            return Err(SaveError::ChangedOnDisk);
        }
        fs::rename(tmp, path)?;
        // The rename itself must survive a crash too.
        platform::fs::sync_dir(dir)?;
        let meta = fs::metadata(path)?;
        Ok(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            hash: Sha256::digest(bytes).into(),
        })
    })();
    if written.is_err() {
        // Ours, created above: remove it so failures leave nothing behind.
        let _ = fs::remove_file(tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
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

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn feeds_round_trip_through_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("config").join(domain::product::BINARY);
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
        let names: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["feeds.toml"], "no temporary file left");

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

    #[cfg(unix)]
    #[test]
    fn a_file_left_open_to_others_is_made_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        fs::write(&path, "version = 1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Ok);
        assert_eq!(mode(&path), 0o600);
        store
            .add(draft("New", "https://feeds.example/rss"))
            .unwrap();
        store.save().unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_temporary_path_is_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let target = dir.path().join("elsewhere");
        fs::write(&target, "the user's file").unwrap();
        let tmp = dir.path().join(".feeds.toml.0000000000000000.tmp");
        symlink(&target, &tmp).unwrap();
        let err = replace_file(&path, &tmp, b"version = 1\n", None).unwrap_err();
        assert!(
            matches!(&err, SaveError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists),
            "{err:?}"
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "the user's file");
        assert!(!path.exists());
        // A dangling link, which O_CREAT alone would follow, too.
        fs::remove_file(&target).unwrap();
        assert!(replace_file(&path, &tmp, b"version = 1\n", None).is_err());
        assert!(!target.exists(), "nothing was created through the link");
        assert!(
            tmp.symlink_metadata().unwrap().file_type().is_symlink(),
            "and the link is not ours to remove"
        );

        // Each save picks a new name.
        assert_ne!(temp_path(&path).unwrap(), temp_path(&path).unwrap());
        let name = temp_path(&path).unwrap();
        let name = name.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(".feeds.toml.") && name.len() == ".feeds.toml.".len() + 16 + 4,
            "{name}"
        );
    }

    #[test]
    fn a_file_changed_since_it_was_loaded_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let mut store = FeedsStore::load(path.clone());
        store.add(torznab()).unwrap();
        store.save().unwrap();
        // Saving again after our own save is fine.
        store
            .add(draft("Second", "https://feeds.example/rss"))
            .unwrap();
        store.save().unwrap();

        // Another window, or the user, writes the file meanwhile.
        let mut other = FeedsStore::load(path.clone());
        other
            .add(draft("Third", "https://feeds.example/atom"))
            .unwrap();
        other.save().unwrap();
        let theirs = fs::read_to_string(&path).unwrap();
        store
            .add(draft("Mine", "https://feeds.example/mine"))
            .unwrap();
        assert!(matches!(store.save(), Err(SaveError::ChangedOnDisk)));
        assert_eq!(fs::read_to_string(&path).unwrap(), theirs, "theirs is kept");

        // Same size and time, other content: the hash tells them apart.
        let mut store = FeedsStore::load(path.clone());
        let before = fs::metadata(&path).unwrap();
        let swapped = theirs.replacen("Third", "Thir2", 1);
        assert_eq!(swapped.len(), theirs.len());
        fs::write(&path, &swapped).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(before.modified().unwrap())
            .unwrap();
        store
            .add(draft("Mine", "https://feeds.example/mine"))
            .unwrap();
        assert!(matches!(store.save(), Err(SaveError::ChangedOnDisk)));
        assert_eq!(fs::read_to_string(&path).unwrap(), swapped);

        // Deleted, or created, behind its back.
        let mut store = FeedsStore::load(path.clone());
        fs::remove_file(&path).unwrap();
        assert!(matches!(store.save(), Err(SaveError::ChangedOnDisk)));
        assert!(!path.exists());
        let mut fresh = FeedsStore::load(path.clone());
        fs::write(&path, "version = 1\n").unwrap();
        fresh
            .add(draft("Mine", "https://feeds.example/mine"))
            .unwrap();
        assert!(matches!(fresh.save(), Err(SaveError::ChangedOnDisk)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "version = 1\n");

        // A newer build rewrote it: refused as changed, and loading it
        // again tells why it cannot be written.
        let mut store = FeedsStore::load(path.clone());
        fs::write(&path, "version = 9\n").unwrap();
        assert!(matches!(store.save(), Err(SaveError::ChangedOnDisk)));
        assert_eq!(
            FeedsStore::load(path.clone()).state(),
            &FileState::TooNew(9)
        );
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["feeds.toml"], "no temporary file left");
    }

    #[test]
    fn fields_this_build_does_not_know_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let text = "\
version = 1
sync = \"later\"

[[feed]]
id = \"f-good\"
name = \"Good\"
kind = \"rss\"
url = \"https://feeds.example/rss?q={query}\"
priority = 3

[feed.headers]
accept = \"application/rss+xml\"

[[feed]]
id = \"f-gone\"
name = \"Gone\"
kind = \"rss\"
url = \"https://feeds.example/gone\"
note = \"dropped with its feed\"

[future]
flag = true
";
        fs::write(&path, text).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Ok);
        let gone = FeedId::parse("f-gone").unwrap();
        store.remove(&gone).unwrap();
        let good = FeedId::parse("f-good").unwrap();
        let mut edit = store.feed(&good).unwrap().draft();
        edit.name = "Renamed".into();
        store.update(&good, edit).unwrap();
        store.save().unwrap();

        let saved: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["sync"].as_str(), Some("later"));
        assert_eq!(saved["future"]["flag"].as_bool(), Some(true));
        let feeds = saved["feed"].as_array().unwrap();
        assert_eq!(feeds.len(), 1);
        assert_eq!(feeds[0]["name"].as_str(), Some("Renamed"));
        assert_eq!(
            feeds[0]["priority"].as_integer(),
            Some(3),
            "kept through an edit"
        );
        assert_eq!(
            feeds[0]["headers"]["accept"].as_str(),
            Some("application/rss+xml")
        );
        assert!(!fs::read_to_string(&path).unwrap().contains("dropped"));
        // And it still loads.
        assert_eq!(FeedsStore::load(path).feeds().len(), 1);
    }

    #[test]
    fn a_file_from_before_media_reads_as_manga_and_is_saved_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let text = "\
version = 1

[[feed]]
id = \"f-old\"
name = \"Feed A\"
kind = \"rss\"
url = \"https://feeds.example/search?q={query}\"
priority = 3
";
        fs::write(&path, text).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Ok);
        let old = FeedId::parse("f-old").unwrap();
        assert_eq!(store.feed(&old).unwrap().media(), [FeedMedia::Manga]);
        assert!(store.feed(&old).unwrap().serves(FeedMedia::Manga));
        assert!(!store.feed(&old).unwrap().serves(FeedMedia::Anime));
        // Loading alone writes nothing.
        assert_eq!(fs::read_to_string(&path).unwrap(), text);

        store.save().unwrap();
        let saved: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let feed = &saved["feed"].as_array().unwrap()[0];
        assert_eq!(feed["media"], toml::Value::Array(vec!["manga".into()]));
        assert_eq!(feed["priority"].as_integer(), Some(3), "kept");

        let mut edit = store.feed(&old).unwrap().draft();
        edit.media = vec![FeedMedia::Anime, FeedMedia::Manga];
        store.update(&old, edit).unwrap();
        store.save().unwrap();
        let back = FeedsStore::load(path.clone());
        assert_eq!(
            back.feed(&old).unwrap().media(),
            [FeedMedia::Manga, FeedMedia::Anime]
        );
        assert!(fs::read_to_string(&path).unwrap().contains("priority = 3"));
    }

    #[test]
    fn media_of_a_newer_build_is_kept_and_none_at_all_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let text = "\
version = 1

[[feed]]
id = \"f-a\"
name = \"Feed A\"
kind = \"rss\"
url = \"https://feeds.example/search?q={query}\"
media = [\"later-kind\", \"anime\"]
";
        fs::write(&path, text).unwrap();
        let mut store = FeedsStore::load(path.clone());
        assert_eq!(store.state(), &FileState::Ok);
        let a = FeedId::parse("f-a").unwrap();
        assert_eq!(store.feed(&a).unwrap().media(), [FeedMedia::Anime]);
        let mut edit = store.feed(&a).unwrap().draft();
        edit.media = vec![FeedMedia::Manga];
        store.update(&a, edit).unwrap();
        store.save().unwrap();
        let saved: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved["feed"].as_array().unwrap()[0]["media"],
            toml::Value::Array(vec!["manga".into(), "later-kind".into()]),
            "the value this build does not know is written back"
        );

        // A feed searched for nothing this build knows, or for nothing at
        // all, is reported, and the file kept.
        for media in ["[]", "[\"later-kind\"]"] {
            let text = format!(
                "version = 1\n\n[[feed]]\nid = \"f-b\"\nname = \"Feed B\"\nkind = \"rss\"\n\
                 url = \"https://feeds.example/search?q={{query}}\"\nmedia = {media}\n"
            );
            fs::write(&path, &text).unwrap();
            let mut store = FeedsStore::load(path.clone());
            assert!(
                matches!(store.state(), FileState::Invalid(p) if p.len() == 1),
                "{media}: {:?}",
                store.state()
            );
            assert!(store.save().is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn media_is_kept_once_each_in_a_fixed_order() {
        let id = FeedId::parse("f-1").unwrap();
        let feed = Feed::new(
            id.clone(),
            FeedDraft {
                media: vec![FeedMedia::Anime, FeedMedia::Manga, FeedMedia::Anime],
                ..draft("Feed A", "https://feeds.example/search?q={query}")
            },
        )
        .unwrap();
        assert_eq!(feed.media(), [FeedMedia::Manga, FeedMedia::Anime]);
        assert!(feed.serves(FeedMedia::Anime));
        let off = Feed::new(
            id,
            FeedDraft {
                enabled: false,
                ..feed.draft()
            },
        )
        .unwrap();
        assert!(!off.serves(FeedMedia::Manga), "an off feed serves nothing");
        for kind in [
            domain::library::MediaKind::Manga,
            domain::library::MediaKind::Anime,
        ] {
            assert_eq!(FeedMedia::of(kind).kind(), kind);
            assert_eq!(
                FeedMedia::parse(FeedMedia::of(kind).as_str()),
                Some(FeedMedia::of(kind))
            );
        }
        assert_eq!(FeedMedia::parse("Manga"), None, "names are exact");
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
