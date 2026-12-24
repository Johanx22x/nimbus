// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Video files in the library scanner (M3 plan, scope 14).
//!
//! A series folder that holds at least one video file, directly or in a
//! folder inside it (a season folder), is an anime work; each video is an
//! episode. What the scanner reads:
//!
//! - **Videos**: `.mkv`, `.webm`, `.mp4` and `.m4v` files whose first
//!   bytes [`domain::media::sniff`] recognises. The extension only picks
//!   which files are read; a file it names that does not sniff as
//!   Matroska, `WebM` or MP4 is skipped.
//! - **Numbers**: [`parser::anime::parse`] on the file name gives the
//!   episode and the season. A name with no season takes the one of the
//!   nearest folder that gives one (`Season 2`, `Example Anime S2`).
//!   Specials, films, openings and other extras get no number.
//! - **Companions**: external subtitles (`.ass`, `.ssa`, `.srt`, `.vtt`,
//!   at most [`MAX_SUBTITLE_BYTES`], whose first 4 KiB look like that
//!   format) and audio (`.mka`, at most [`MAX_AUDIO_BYTES`], sniffed as
//!   Matroska). Each is paired with one video of the nearest folder at or
//!   above it that holds videos (`pair`). Font files (`.ttf`, `.otf`,
//!   `.ttc`), loose or in a fonts folder, are left as they are: the
//!   player is pointed at them when it plays, they are not recorded.
//!   Neither is artwork or media-server metadata (posters, `.nfo`).
//! - **Identity**: the partial hash of ADR 0025 (`partial_hash`,
//!   `hash_scheme = 2`), read again only when the size, the modification
//!   time or the stored scheme changed.
//!
//! Never read: links of any kind, special files, hidden entries, files a
//! download is still writing (`is_partial`), folders more than
//! [`MAX_DEPTH`] below the series folder, and entries past
//! [`MAX_SERIES_ENTRIES`] in one series.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use domain::{
    episode::Season,
    library::{
        ChapterFile, Companion, CompanionRole, ContentHash, HashScheme, Number, ScannedChapter,
        ScannedVideo,
    },
    media,
    playback::MAX_LABEL_LEN,
};
use parser::anime::{self, Kind};
use sha2::{Digest, Sha256};

use platform::fs::FileId;

use super::{KnownFiles, entries, extension, timestamp};

/// Video extensions read, in lowercase.
pub(crate) const VIDEOS: &[&str] = &["mkv", "webm", "mp4", "m4v"];
/// External subtitle extensions read, in lowercase.
pub(crate) const SUBTITLES: &[&str] = &["ass", "ssa", "srt", "vtt"];
/// External audio extensions read, in lowercase.
pub(crate) const AUDIO: &[&str] = &["mka"];
/// Font extensions, left alone without counting them as skipped.
pub(crate) const FONTS: &[&str] = &["ttf", "otf", "ttc"];
/// Artwork and media-server metadata beside the episodes, left alone
/// without counting them as skipped.
pub(crate) const ARTWORK: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "nfo"];

/// Name endings of files a download is still writing, in lowercase.
const PARTIAL: &[&str] = &[
    ".part",
    ".partial",
    ".crdownload",
    ".download",
    ".tmp",
    ".!qb",
    ".!ut",
    "~",
];

/// How deep folders inside a series folder are read: `Season 1/` is one
/// level, `Subs/Episode 1/` two.
pub const MAX_DEPTH: usize = 2;

/// Most entries read below one series folder; the rest are skipped.
pub const MAX_SERIES_ENTRIES: usize = 20_000;

/// Most companions recorded for one video; the rest are skipped.
pub const MAX_COMPANIONS: usize = 32;

/// Largest external subtitle file recorded (M3 plan, threat model).
pub const MAX_SUBTITLE_BYTES: u64 = 16 << 20;

/// Largest external audio file recorded (M3 plan, threat model).
pub const MAX_AUDIO_BYTES: u64 = 2 << 30;

/// The span hashed at each end of a video file (ADR 0025).
pub const PARTIAL_SPAN: u64 = 16 << 20;

/// What a file name says a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Video,
    Companion(CompanionRole),
    /// Fonts and artwork: neither recorded nor counted as skipped.
    Left,
}

/// What `name`'s extension makes it a candidate for, if anything.
pub(crate) fn class(name: &str) -> Option<Class> {
    let ext = extension(Path::new(name))?;
    let ext = ext.as_str();
    if VIDEOS.contains(&ext) {
        Some(Class::Video)
    } else if SUBTITLES.contains(&ext) {
        Some(Class::Companion(CompanionRole::Subtitle))
    } else if AUDIO.contains(&ext) {
        Some(Class::Companion(CompanionRole::Audio))
    } else if FONTS.contains(&ext) || ARTWORK.contains(&ext) {
        Some(Class::Left)
    } else {
        None
    }
}

/// Whether `name` is a file a download is still writing.
pub(crate) fn is_partial(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    PARTIAL.iter().any(|end| lower.ends_with(end))
}

/// A video or companion candidate found by [`walk`].
pub(crate) struct Found {
    /// Absolute path.
    pub(crate) path: PathBuf,
    /// Path relative to the library folder.
    pub(crate) rel: PathBuf,
    /// The file name.
    pub(crate) name: String,
    pub(crate) meta: fs::Metadata,
    /// Which file the listing saw.
    pub(crate) id: FileId,
}

/// What a series folder (or the library folder's loose files) holds.
#[derive(Default)]
pub(crate) struct Files {
    pub(crate) videos: Vec<Found>,
    pub(crate) subtitles: Vec<Found>,
    pub(crate) audio: Vec<Found>,
    /// Entries that are none of these and are not left out on purpose.
    pub(crate) skipped: usize,
}

impl Files {
    /// Sorts a candidate in, or counts it as skipped. Hidden entries and
    /// fonts are left out without counting.
    pub(crate) fn push(&mut self, root: &Path, name: String, path: PathBuf, meta: fs::Metadata) {
        if !meta.is_file() {
            tracing::warn!("skipped {}: not a regular file", path.display());
            self.skipped += 1;
            return;
        }
        if is_partial(&name) {
            self.skipped += 1;
            return;
        }
        let Ok(rel) = path.strip_prefix(root).map(Path::to_owned) else {
            self.skipped += 1;
            return;
        };
        let id = match FileId::listed(&path, &meta) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", path.display());
                self.skipped += 1;
                return;
            }
        };
        let found = Found {
            path,
            rel,
            name,
            meta,
            id,
        };
        match class(&found.name) {
            Some(Class::Video) => self.videos.push(found),
            Some(Class::Companion(CompanionRole::Subtitle)) => self.subtitles.push(found),
            Some(Class::Companion(CompanionRole::Audio)) => self.audio.push(found),
            Some(Class::Left) => {}
            None => self.skipped += 1,
        }
    }
}

/// Reads the series folder `dir` and the folders inside it, down to
/// [`MAX_DEPTH`].
pub(crate) fn walk(root: &Path, dir: &Path) -> Files {
    let mut files = Files::default();
    let mut left = MAX_SERIES_ENTRIES;
    walk_into(root, dir, 0, &mut files, &mut left);
    files
}

pub(crate) fn walk_into(
    root: &Path,
    dir: &Path,
    depth: usize,
    files: &mut Files,
    left: &mut usize,
) {
    let list = match entries(dir) {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!("cannot read {}: {err}", dir.display());
            files.skipped += 1;
            return;
        }
    };
    let total = list.len();
    for (at, (name, path, meta)) in list.into_iter().enumerate() {
        if *left == 0 {
            tracing::warn!(
                "{} holds too many entries; the rest are left out",
                dir.display()
            );
            files.skipped += total - at;
            return;
        }
        *left -= 1;
        if meta.is_dir() {
            if depth < MAX_DEPTH {
                walk_into(root, &path, depth + 1, files, left);
            } else {
                files.skipped += 1;
            }
        } else {
            files.push(root, name, path, meta);
        }
    }
}

/// The name without its last extension.
pub(crate) fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Episode and season a name gives, as the parser reads them. Extras
/// (specials, films, openings) get no episode.
pub(crate) fn numbers(name: &str) -> (Option<Number>, Option<Season>) {
    let parsed = anime::parse(name);
    let season = parsed
        .season
        .filter(|s| !s.is_range())
        .map(|s| Season::new(s.start));
    let episode = parsed
        .episodes
        .filter(|_| parsed.kind == Kind::Regular)
        .as_ref()
        .and_then(super::number);
    (episode, season)
}

/// The season a folder name gives, if any.
pub(crate) fn folder_season(name: &str) -> Option<Season> {
    anime::parse(name)
        .season
        .filter(|s| !s.is_range())
        .map(|s| Season::new(s.start))
}

/// The episode and season of a video whose name without its extension
/// is `stem`, in the folder `dir`: what its name gives, the season else
/// from the nearest folder that gives one. The file selection of a
/// torrent numbers its videos the same way.
pub(crate) fn video_numbers(stem: &str, dir: &Path) -> (Option<Number>, Option<Season>) {
    let (number, own_season) = numbers(stem);
    let season = own_season.or_else(|| {
        dir.ancestors()
            .take_while(|d| !d.as_os_str().is_empty())
            .find_map(|d| d.file_name()?.to_str().and_then(folder_season))
    });
    (number, season)
}

/// A video with what its name says.
struct Episode {
    found: Found,
    /// Its folder, relative to the library folder.
    dir: PathBuf,
    stem: String,
    number: Option<Number>,
    season: Option<Season>,
    hash: ContentHash,
    companions: Vec<Companion>,
}

/// Language and label from the part of a companion's name that is not
/// its video's: `en`, `Signs.en`, `[pt-BR] Full`. The language is the
/// last dot-separated word that looks like a language tag; the other
/// words make the label.
pub(crate) fn language_and_label(suffix: &str) -> (Option<String>, Option<String>) {
    let mut language = None;
    let mut rest = Vec::new();
    for word in suffix.split('.') {
        let bare = word
            .trim()
            .trim_matches(|c| matches!(c, '[' | ']' | '(' | ')'));
        if looks_like_language(bare) {
            if let Some(earlier) = language.replace(bare.to_owned()) {
                rest.push(earlier);
            }
        } else if !word.trim().is_empty() {
            rest.push(word.trim().to_owned());
        }
    }
    // The store refuses every hidden character, the joiner and the
    // variation selectors the one-line cleanup keeps included.
    let label: String = domain::text::single_line(&rest.join(" "))
        .chars()
        .filter(|&c| !domain::text::is_hidden(c))
        .collect();
    let label = label.trim();
    let label = (!label.is_empty()).then(|| label.chars().take(MAX_LABEL_LEN).collect());
    (language, label)
}

/// Words of two or three letters that are not languages in file names.
const NOT_LANGUAGES: &[&str] = &[
    "sdh", "cc", "sub", "subs", "dub", "raw", "ost", "op", "ed", "sp", "tv", "bd", "web", "dvd",
    "sup", "pgs", "alt", "fix", "new", "old", "the", "and",
];

/// A language tag as file names spell it: two or three letters, then
/// optionally `-` and a region or script of two to four letters or
/// digits (`en`, `jpn`, `pt-BR`, `es-419`, `zh-Hans`). Such a tag is at
/// most 8 bytes, well inside the store's 16.
fn looks_like_language(word: &str) -> bool {
    let (primary, region) = word
        .split_once('-')
        .map_or((word, None), |(p, r)| (p, Some(r)));
    let primary_ok = (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_alphabetic())
        && !NOT_LANGUAGES.contains(&primary.to_ascii_lowercase().as_str());
    let region_ok = region
        .is_none_or(|r| (2..=4).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric()));
    primary_ok && region_ok
}

/// What of a companion's name is not its video's, when it is not paired
/// by its name: what follows the first dot of its stem, the last
/// bracket that ends it (`Episode 02 [eng].ass`), or the whole stem when
/// that is a plain word without digits (`English.ass`).
pub(crate) fn loose_suffix(name: &str) -> &str {
    let stem = stem(name);
    if let Some((_, after)) = stem.split_once('.') {
        return after;
    }
    for (open, close) in [('[', ']'), ('(', ')')] {
        if let Some(inner) = stem.strip_suffix(close)
            && let Some((_, last)) = inner.rsplit_once(open)
        {
            return last;
        }
    }
    if stem.bytes().any(|b| b.is_ascii_digit()) {
        ""
    } else {
        stem
    }
}

/// What [`pair`] knows of a video.
pub(crate) struct Target<'a> {
    /// Its folder, relative to the library folder.
    pub(crate) dir: &'a Path,
    /// Its name without the extension.
    pub(crate) stem: &'a str,
    pub(crate) number: Option<Number>,
    pub(crate) season: Option<Season>,
}

/// The videos [`pair`] picks from, indexed by folder.
pub(crate) struct Targets<'a> {
    list: Vec<Target<'a>>,
    by_dir: HashMap<&'a Path, Vec<usize>>,
}

impl<'a> Targets<'a> {
    pub(crate) fn new(list: Vec<Target<'a>>) -> Self {
        let mut by_dir: HashMap<&'a Path, Vec<usize>> = HashMap::new();
        for (i, t) in list.iter().enumerate() {
            by_dir.entry(t.dir).or_default().push(i);
        }
        Self { list, by_dir }
    }
}

/// Picks the video of `targets` a companion belongs to, and the part of
/// its name that says what it holds. Rules, in order, among the videos
/// of the nearest folder at or above the companion's that holds any:
///
/// 1. its name is a video's stem, a dot, then anything (`Ep 03.en.ass`
///    goes with `Ep 03.mkv`); the longest such stem wins;
/// 2. it sits in a folder named as a video's stem (`Subs/Ep 03/en.ass`),
///    the nearest such folder winning;
/// 3. its name gives the episode (and season, when both give one) of
///    exactly one video;
/// 4. that folder holds exactly one video.
///
/// Otherwise it belongs to none.
pub(crate) fn pair<'a>(
    targets: &Targets<'_>,
    companion: &Path,
    name: &'a str,
) -> Option<(usize, &'a str)> {
    let mut dir = companion.parent()?;
    let here: Vec<(usize, &Target<'_>)> = loop {
        if let Some(found) = targets.by_dir.get(dir) {
            break found.iter().map(|&i| (i, &targets.list[i])).collect();
        }
        dir = dir.parent()?;
    };
    let ext_len = extension(Path::new(name)).map_or(0, |e| e.len() + 1);
    let by_stem = here
        .iter()
        .filter(|(_, t)| {
            name.strip_prefix(t.stem)
                .is_some_and(|rest| rest.starts_with('.'))
        })
        .max_by_key(|(_, t)| t.stem.len());
    if let Some(&(i, t)) = by_stem {
        let suffix = name
            .get(t.stem.len() + 1..name.len() - ext_len)
            .unwrap_or("");
        return Some((i, suffix));
    }
    let own_dir = companion.parent()?;
    if own_dir != dir {
        // The folder nearest the companion that is named after a video.
        let named = own_dir
            .strip_prefix(dir)
            .ok()?
            .components()
            .rev()
            .filter_map(|c| c.as_os_str().to_str())
            .find_map(|folder| here.iter().find(|(_, t)| t.stem == folder));
        if let Some(&(i, _)) = named {
            return Some((i, self::stem(name)));
        }
    }
    let (number, season) = companion_numbers(name);
    if number.is_some() {
        let mut same = here.iter().filter(|(_, t)| {
            t.number == number && (season.is_none() || t.season.is_none() || t.season == season)
        });
        if let (Some(&(i, _)), None) = (same.next(), same.next()) {
            return Some((i, loose_suffix(name)));
        }
    }
    match here.as_slice() {
        [(i, _)] => Some((*i, loose_suffix(name))),
        _ => None,
    }
}

/// Episode and season of a companion's name: the stem, or what comes
/// before its first dot (`Example - 03.en.ass`).
fn companion_numbers(name: &str) -> (Option<Number>, Option<Season>) {
    let stem = stem(name);
    let found = numbers(stem);
    if found.0.is_some() {
        return found;
    }
    stem.split_once('.')
        .map_or(found, |(head, _)| numbers(head))
}

/// The first `len` bytes of `file`, fewer only at its end.
fn head(file: &mut fs::File, len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    file.take(len as u64).read_to_end(&mut out)?;
    Ok(out)
}

/// Opens `path`, which must still be the file `id` the listing saw,
/// whose metadata was `listed`, of the same length.
fn open_listed(path: &Path, listed: &fs::Metadata, id: FileId) -> io::Result<fs::File> {
    let file = reader::open_file(path)?;
    let meta = file.metadata()?;
    if FileId::opened(&file, &meta)? != id || meta.len() != listed.len() {
        return Err(io::Error::other("the file changed while scanning"));
    }
    Ok(file)
}

/// ADR 0025's partial hash of a file of `size` bytes: SHA-256 over the
/// size (eight bytes, little-endian), then its first and last `span`
/// bytes, or all of it when it is at most twice `span`. Fails when the
/// file holds fewer bytes than `size`.
pub(crate) fn partial_hash<F: Read + Seek>(
    file: &mut F,
    size: u64,
    span: u64,
) -> io::Result<ContentHash> {
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    file.seek(SeekFrom::Start(0))?;
    if size <= span.saturating_mul(2) {
        hash_exactly(file, size, &mut hasher)?;
    } else {
        hash_exactly(file, span, &mut hasher)?;
        file.seek(SeekFrom::Start(size - span))?;
        hash_exactly(file, span, &mut hasher)?;
    }
    Ok(ContentHash::from_bytes(hasher.finalize().into()))
}

fn hash_exactly(file: &mut impl Read, len: u64, hasher: &mut Sha256) -> io::Result<()> {
    let mut left = len;
    let mut buf = vec![0; 256 * 1024];
    while left > 0 {
        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the file is shorter than it was listed",
            ));
        }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

/// A video's identity: `None` when its first bytes are not a container
/// the player is given. `stored` is the digest to keep when the file is
/// unchanged; the header is read in any case.
fn probe_video(
    path: &Path,
    listed: &fs::Metadata,
    id: FileId,
    stored: Option<ContentHash>,
) -> io::Result<Option<ContentHash>> {
    let mut file = open_listed(path, listed, id)?;
    if media::sniff(&head(&mut file, media::SNIFF_LEN)?).is_none() {
        return Ok(None);
    }
    if let Some(hash) = stored {
        return Ok(Some(hash));
    }
    partial_hash(&mut file, listed.len(), PARTIAL_SPAN).map(Some)
}

/// Whether one of the videos of `files` sniffs as a container the
/// player is given. Only heads are read, up to the first that does.
pub(crate) fn holds_video(files: &Files) -> bool {
    files.videos.iter().any(|found| {
        open_listed(&found.path, &found.meta, found.id)
            .and_then(|mut file| head(&mut file, media::SNIFF_LEN))
            .is_ok_and(|head| media::sniff(&head).is_some())
    })
}

/// How many leading bytes of a subtitle file are looked at.
const SUBTITLE_HEAD: usize = 4096;

/// Whether the first bytes of a subtitle file look like `ext`'s format.
/// UTF-8 (with or without a byte order mark) and UTF-16 with one are
/// read; nothing past the head is.
pub(crate) fn looks_like_subtitle(head: &[u8], ext: &str) -> bool {
    let text = match head {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => {
            let body = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
            if body.contains(&0) {
                return false;
            }
            String::from_utf8_lossy(body).into_owned()
        }
    };
    let text = text.trim_start();
    match ext {
        "ass" | "ssa" => text
            .get(..13)
            .is_some_and(|s| s.eq_ignore_ascii_case("[script info]")),
        "vtt" => text
            .strip_prefix("WEBVTT")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n'])),
        "srt" => {
            let first = text.lines().next().unwrap_or("").trim();
            !first.is_empty()
                && first.len() <= 9
                && first.bytes().all(|b| b.is_ascii_digit())
                && text.contains("-->")
        }
        _ => false,
    }
}

fn utf16(bytes: &[u8], word: fn([u8; 2]) -> u16) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let words: Vec<u16> = pairs.iter().map(|&p| word(p)).collect();
    if words.contains(&0) {
        return String::new();
    }
    String::from_utf16_lossy(&words)
}

/// Whether a companion of `len` bytes is within its role's cap.
pub(crate) fn companion_size_ok(role: CompanionRole, len: u64) -> bool {
    let cap = match role {
        CompanionRole::Subtitle => MAX_SUBTITLE_BYTES,
        CompanionRole::Audio => MAX_AUDIO_BYTES,
    };
    len > 0 && len <= cap
}

/// How many leading bytes of a companion of `role` its check reads.
pub(crate) const fn companion_head_len(role: CompanionRole) -> usize {
    match role {
        CompanionRole::Subtitle => SUBTITLE_HEAD,
        CompanionRole::Audio => media::SNIFF_LEN,
    }
}

/// Whether the first bytes of a companion of `role` whose extension is
/// `ext` (lowercase) are what that extension says: a subtitle of that
/// format, or Matroska audio.
pub(crate) fn companion_head_ok(role: CompanionRole, ext: &str, head: &[u8]) -> bool {
    match role {
        CompanionRole::Subtitle => looks_like_subtitle(head, ext),
        CompanionRole::Audio => media::sniff(head) == Some(media::Container::Matroska),
    }
}

/// Whether a companion file is what its extension says, within its cap.
fn companion_ok(found: &Found, role: CompanionRole) -> io::Result<bool> {
    if !companion_size_ok(role, found.meta.len()) {
        return Ok(false);
    }
    let mut file = open_listed(&found.path, &found.meta, found.id)?;
    let ext = extension(&found.path).unwrap_or_default();
    Ok(companion_head_ok(
        role,
        &ext,
        &head(&mut file, companion_head_len(role))?,
    ))
}

/// An episode the scanner keeps, with the title its own name gives (for
/// loose files, which are grouped by it).
pub(crate) struct Scanned {
    pub(crate) chapter: ScannedChapter,
    pub(crate) title: Option<String>,
}

/// Scans the videos of `files` into episodes, with their companions.
/// The series folder sits directly in the library folder, so its name
/// and the names of the folders between it and a video may give the
/// season. `budget` is how many more videos may be taken; every video,
/// companion or file left out adds to `skipped`.
pub(crate) fn episodes(
    files: Files,
    known: &KnownFiles,
    budget: &mut usize,
    skipped: &mut usize,
) -> Vec<Scanned> {
    *skipped += files.skipped;
    let mut list: Vec<Episode> = Vec::new();
    let mut titles = Vec::new();
    let mut videos = files.videos;
    videos.sort_by(|a, b| {
        reader::natural_cmp(
            &platform::path::slashed(&a.rel),
            &platform::path::slashed(&b.rel),
        )
    });
    for found in videos {
        if *budget == 0 {
            *skipped += 1;
            continue;
        }
        let (size, modified) = (found.meta.len(), timestamp(&found.meta));
        let stored = known
            .get(&found.rel)
            .filter(|k| k.size == size && k.modified == modified && k.scheme == HashScheme::Partial)
            .map(|k| k.hash);
        let hash = match probe_video(&found.path, &found.meta, found.id, stored) {
            Ok(Some(hash)) => hash,
            Ok(None) => {
                tracing::info!(
                    "skipped {}: not a Matroska, WebM or MP4 file",
                    found.path.display()
                );
                *skipped += 1;
                continue;
            }
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", found.path.display());
                *skipped += 1;
                continue;
            }
        };
        *budget -= 1;
        let dir = found.rel.parent().unwrap_or(Path::new("")).to_owned();
        let stem = stem(&found.name).to_owned();
        let (number, season) = video_numbers(&stem, &dir);
        titles.push(anime::parse(&stem).title.filter(|t| !t.is_empty()));
        list.push(Episode {
            found,
            dir,
            stem,
            number,
            season,
            hash,
            companions: Vec::new(),
        });
    }
    attach(&mut list, files.subtitles, CompanionRole::Subtitle, skipped);
    attach(&mut list, files.audio, CompanionRole::Audio, skipped);
    list.into_iter()
        .zip(titles)
        .map(|(mut episode, title)| {
            episode.companions.sort_by(|a, b| a.path.cmp(&b.path));
            Scanned {
                chapter: ScannedChapter {
                    volume: None,
                    number: episode.number,
                    title: None,
                    file: ChapterFile {
                        path: episode.found.rel,
                        size: episode.found.meta.len(),
                        modified: timestamp(&episode.found.meta),
                        hash: episode.hash,
                    },
                    video: Some(ScannedVideo {
                        season: episode.season,
                        companions: episode.companions,
                    }),
                },
                title,
            }
        })
        .collect()
}

/// The episode a companion goes with, its language and its label.
type Pairing = (usize, (Option<String>, Option<String>));

/// Pairs each companion of `role` with its episode (`pair`) and records
/// the ones that pass their check, up to [`MAX_COMPANIONS`] per episode.
fn attach(list: &mut [Episode], found: Vec<Found>, role: CompanionRole, skipped: &mut usize) {
    let targets = Targets::new(
        list.iter()
            .map(|e| Target {
                dir: &e.dir,
                stem: &e.stem,
                number: e.number,
                season: e.season,
            })
            .collect(),
    );
    let paired: Vec<(Found, Option<Pairing>)> = found
        .into_iter()
        .map(|companion| {
            let to = pair(&targets, &companion.rel, &companion.name)
                .map(|(i, suffix)| (i, language_and_label(suffix)));
            (companion, to)
        })
        .collect();
    drop(targets);
    for (companion, to) in paired {
        let Some((i, (language, label))) = to else {
            *skipped += 1;
            continue;
        };
        if list[i].companions.len() == MAX_COMPANIONS {
            tracing::warn!(
                "{} has more than {MAX_COMPANIONS} companions; the rest are left out",
                list[i].found.path.display()
            );
            *skipped += 1;
            continue;
        }
        match companion_ok(&companion, role) {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!(
                    "skipped {}: not a {} file the app records",
                    companion.path.display(),
                    role.as_str()
                );
                *skipped += 1;
                continue;
            }
            Err(err) => {
                tracing::warn!("cannot read {}: {err}", companion.path.display());
                *skipped += 1;
                continue;
            }
        }
        list[i].companions.push(Companion {
            path: companion.rel,
            role,
            language,
            label,
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use super::*;

    /// The smallest Matroska file [`media::sniff`] takes: an EBML header
    /// with its `DocType`, then a Segment of unknown size.
    pub(crate) fn mkv() -> Vec<u8> {
        let mut out = vec![0x1A, 0x45, 0xDF, 0xA3, 0x8B, 0x42, 0x82, 0x88];
        out.extend(b"matroska");
        out.extend([0x18, 0x53, 0x80, 0x67, 0xFF]);
        out.extend([0x1F, 0x43, 0xB6, 0x75, 0x80]);
        out
    }

    /// The smallest MP4 file [`media::sniff`] takes: an `ftyp` box.
    pub(crate) fn mp4() -> Vec<u8> {
        let mut out = vec![0, 0, 0, 24];
        out.extend(b"ftypisom");
        out.extend([0, 0, 2, 0]);
        out.extend(b"isommp42");
        out.extend([0, 0, 0, 8]);
        out.extend(b"free");
        out
    }

    #[test]
    fn the_test_headers_sniff() {
        assert_eq!(media::sniff(&mkv()), Some(media::Container::Matroska));
        assert_eq!(media::sniff(&mp4()), Some(media::Container::Mp4));
    }

    #[test]
    fn names_are_classed_by_extension_and_partial_ends() {
        assert_eq!(class("Kite - 01.MKV"), Some(Class::Video));
        assert_eq!(class("a.webm"), Some(Class::Video));
        assert_eq!(class("a.mp4"), Some(Class::Video));
        assert_eq!(class("a.m4v"), Some(Class::Video));
        assert_eq!(
            class("a.ass"),
            Some(Class::Companion(CompanionRole::Subtitle))
        );
        for ext in ["ssa", "srt", "vtt"] {
            assert_eq!(
                class(&format!("a.{ext}")),
                Some(Class::Companion(CompanionRole::Subtitle))
            );
        }
        assert_eq!(class("a.mka"), Some(Class::Companion(CompanionRole::Audio)));
        for ext in ["ttf", "otf", "TTC"] {
            assert_eq!(class(&format!("a.{ext}")), Some(Class::Left));
        }
        assert_eq!(class("poster.JPG"), Some(Class::Left));
        assert_eq!(class("Kite.nfo"), Some(Class::Left));
        assert_eq!(class("a.avi"), None);
        assert_eq!(class("mkv"), None);
        for name in [
            "a.mkv.part",
            "a.mkv.PARTIAL",
            "a.mkv.crdownload",
            "a.mkv.download",
            "a.mkv.tmp",
            "a.mkv.!qB",
            "a.mkv.!ut",
            "a.mkv~",
        ] {
            assert!(is_partial(name), "{name}");
        }
        assert!(!is_partial("a.mkv"));
        assert!(!is_partial("part.mkv"));
    }

    #[test]
    fn languages_and_labels_come_from_the_suffix() {
        let ll = |s: &str| language_and_label(s);
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(ll(""), (None, None));
        assert_eq!(ll("en"), (some("en"), None));
        assert_eq!(ll("Signs.en"), (some("en"), some("Signs")));
        assert_eq!(ll("en.Signs"), (some("en"), some("Signs")));
        assert_eq!(ll("[pt-BR]"), (some("pt-BR"), None));
        assert_eq!(ll("es-419.Full"), (some("es-419"), some("Full")));
        assert_eq!(ll("(jpn)"), (some("jpn"), None));
        // The last tag wins; an earlier one stays in the label.
        assert_eq!(ll("en.ja"), (some("ja"), some("en")));
        assert_eq!(ll("sdh.en"), (some("en"), some("sdh")));
        assert_eq!(ll("Full Subs"), (None, some("Full Subs")));
        assert_eq!(ll("english"), (None, some("english")));
        assert_eq!(ll("e"), (None, some("e")));
        assert_eq!(ll("en-"), (None, some("en-")));
        assert_eq!(ll("en-b"), (None, some("en-b")));
        assert_eq!(ll("en-abcde"), (None, some("en-abcde")));
        assert_eq!(ll("e1"), (None, some("e1")));
        assert_eq!(ll("zh-Hans"), (some("zh-Hans"), None));
        assert_eq!(ll("en-a_c"), (None, some("en-a_c")));
        // Hidden characters never reach the label.
        assert_eq!(ll("Si\u{202e}gns"), (None, some("Signs")));
        // Nor do the joiner and variation selectors the one-line cleanup
        // keeps after a visible character: the store refuses them.
        assert_eq!(ll("\u{2764}\u{fe0f}.en"), (some("en"), some("\u{2764}")));
        assert_eq!(ll("a\u{200d}b"), (None, some("ab")));
        assert_eq!(ll("\u{fe0f}"), (None, None));
        let long = "x".repeat(300);
        assert_eq!(ll(&long).1.unwrap().chars().count(), MAX_LABEL_LEN);
        assert!(!looks_like_language(&"a".repeat(17)));
        assert!(looks_like_language("abc-1234"));
        assert!(!looks_like_language("abc-12345"));
    }

    #[test]
    fn subtitle_heads_are_checked_for_their_format() {
        assert!(looks_like_subtitle(b"[Script Info]\nTitle: x\n", "ass"));
        assert!(looks_like_subtitle(b"\xEF\xBB\xBF[script info]\n", "ssa"));
        assert!(looks_like_subtitle(b"\n  [Script Info]", "ass"));
        assert!(!looks_like_subtitle(b"[Script", "ass"));
        assert!(!looks_like_subtitle(&mkv(), "ass"));
        assert!(!looks_like_subtitle(b"[Script Info]\0", "ass"));
        assert!(looks_like_subtitle(
            b"WEBVTT\n\n00:01.000 --> 00:02.000\n",
            "vtt"
        ));
        assert!(looks_like_subtitle(b"WEBVTT", "vtt"));
        assert!(looks_like_subtitle(b"WEBVTT - title\n", "vtt"));
        assert!(!looks_like_subtitle(b"WEBVTTX\n", "vtt"));
        let srt = b"1\n00:00:01,000 --> 00:00:02,000\nHello\n";
        assert!(looks_like_subtitle(srt, "srt"));
        assert!(looks_like_subtitle(b"\r\n12\r\n00:00 --> 00:01", "srt"));
        assert!(!looks_like_subtitle(b"1\nno arrow\n", "srt"));
        assert!(!looks_like_subtitle(b"one\n00:00 --> 00:01", "srt"));
        assert!(!looks_like_subtitle(b"1234567890\n00:00 --> 00:01", "srt"));
        assert!(looks_like_subtitle(b"123456789\n00:00 --> 00:01", "srt"));
        assert!(!looks_like_subtitle(b"\n\n", "srt"));
        assert!(!looks_like_subtitle(srt, "txt"));
        let utf16 = |text: &str, le: bool| {
            let mut out = if le {
                vec![0xFF, 0xFE]
            } else {
                vec![0xFE, 0xFF]
            };
            for unit in text.encode_utf16() {
                out.extend(if le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            out
        };
        let text = "1\n00:00:01,000 --> 00:00:02,000\n";
        assert!(looks_like_subtitle(&utf16(text, true), "srt"));
        assert!(looks_like_subtitle(&utf16(text, false), "srt"));
        assert!(!looks_like_subtitle(&utf16("1\0\n-->", true), "srt"));
        assert!(!looks_like_subtitle(&utf16(text, true)[1..], "srt"));
    }

    fn sha(parts: &[&[u8]]) -> ContentHash {
        let mut h = Sha256::new();
        for p in parts {
            h.update(p);
        }
        ContentHash::from_bytes(h.finalize().into())
    }

    #[test]
    fn the_partial_hash_covers_the_size_the_head_and_the_tail() {
        let hash = |bytes: &[u8], size: u64| partial_hash(&mut Cursor::new(bytes), size, 4);
        // Short files are hashed whole, after their size.
        let short = b"abcdefgh";
        assert_eq!(hash(short, 8).unwrap(), sha(&[&8u64.to_le_bytes(), short]));
        let long = b"HEADmiddle-partTAIL";
        assert_eq!(
            hash(long, 19).unwrap(),
            sha(&[&19u64.to_le_bytes(), b"HEAD", b"TAIL"])
        );
        // The middle is not read; the ends are.
        assert_eq!(
            hash(long, 19).unwrap(),
            hash(b"HEADxxxxxxxxxxxTAIL", 19).unwrap()
        );
        assert_ne!(
            hash(long, 19).unwrap(),
            hash(b"HEADmiddle-partTAIx", 19).unwrap()
        );
        // A file shorter than listed fails.
        assert!(hash(b"abc", 8).is_err());
        assert!(hash(long, 25).is_err());
        assert_eq!(hash(b"", 0).unwrap(), sha(&[&0u64.to_le_bytes()]));
    }

    #[test]
    fn a_file_outside_the_library_folder_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let path = other.path().join("Kite - 01.mkv");
        std::fs::write(&path, mkv()).unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let mut files = Files::default();
        files.push(dir.path(), "Kite - 01.mkv".into(), path, meta);
        assert_eq!((files.videos.len(), files.skipped), (0, 1));
    }

    #[test]
    fn a_file_is_opened_only_as_it_was_listed() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mkv");
        let b = dir.path().join("b.mkv");
        std::fs::write(&a, b"aaaa").unwrap();
        std::fs::write(&b, b"bbbb").unwrap();
        let listed = |path: &Path| {
            let meta = std::fs::symlink_metadata(path).unwrap();
            let id = FileId::listed(path, &meta).unwrap();
            (meta, id)
        };
        let (meta, id) = listed(&a);
        assert!(open_listed(&a, &meta, id).is_ok());
        // Grown since it was listed.
        std::fs::write(&a, b"aaaaa").unwrap();
        assert!(open_listed(&a, &meta, id).is_err());
        // Another file of the same length in its place.
        std::fs::write(&a, b"aaaa").unwrap();
        let (meta, id) = listed(&a);
        std::fs::rename(&b, &a).unwrap();
        assert!(open_listed(&a, &meta, id).is_err());
    }

    fn target<'a>(dir: &'a str, stem: &'a str, number: Option<u32>) -> Target<'a> {
        Target {
            dir: Path::new(dir),
            stem,
            number: number.map(|n| Number::from_thousandths(n * 1000)),
            season: None,
        }
    }

    #[test]
    fn companions_pair_by_stem_folder_episode_or_alone() {
        let targets = Targets::new(vec![
            target("Kite", "Kite - 01", Some(1)),
            target("Kite", "Kite - 01.5", None),
            target("Kite", "Kite - 02", Some(2)),
            target("Kite/S2", "Kite S2 - 01", Some(1)),
        ]);
        let p = |rel: &str| {
            let path = Path::new(rel);
            let name = path.file_name().unwrap().to_str().unwrap();
            pair(&targets, path, name).map(|(i, s)| (i, s.to_owned()))
        };
        let at = |i: usize, s: &str| Some((i, s.to_owned()));
        // 1. By stem: the longest one wins.
        assert_eq!(p("Kite/Kite - 01.en.ass"), at(0, "en"));
        assert_eq!(p("Kite/Kite - 01.ass"), at(0, ""));
        assert_eq!(p("Kite/Kite - 01.5.Signs.en.ass"), at(1, "Signs.en"));
        assert_eq!(p("Kite/Subs/Kite - 02.en.ass"), at(2, "en"));
        // 2. By the folder named after the video.
        assert_eq!(p("Kite/Subs/Kite - 02/English.ass"), at(2, "English"));
        // 3. By the episode its name gives.
        assert_eq!(p("Kite/Subs/Kite Ep 02 [eng].ass"), at(2, "eng"));
        assert_eq!(p("Kite/Subs/Kite Ep 02 (Signs).ass"), at(2, "Signs"));
        assert_eq!(p("Kite/Subs/02.English.ass"), at(2, "English"));
        // 4. The only video of its folder.
        assert_eq!(p("Kite/S2/English.ass"), at(3, "English"));
        assert_eq!(p("Kite/S2/Subs/track 7.ass"), at(3, ""));
        // Several videos and nothing to tell them apart.
        assert_eq!(p("Kite/English.ass"), None);
        assert_eq!(p("Kite/Kite - 0.ass"), None);
        // No video at or above it.
        assert_eq!(p("Other/x.ass"), None);
        assert_eq!(p("x.ass"), None);
    }

    #[test]
    fn an_episode_number_must_name_one_video() {
        let two = Targets::new(vec![
            target("Kite", "Kite A - 01", Some(1)),
            target("Kite", "Kite B - 01", Some(1)),
            target("Kite", "Kite C - 02", Some(2)),
        ]);
        let p = |rel: &str| {
            let path = Path::new(rel);
            let name = path.file_name().unwrap().to_str().unwrap();
            pair(&two, path, name).map(|(i, _)| i)
        };
        assert_eq!(p("Kite/Subs/Episode 01.ass"), None);
        assert_eq!(p("Kite/Subs/Episode 02.ass"), Some(2));
        let seasons = Targets::new(vec![
            Target {
                season: Some(Season::new(1)),
                ..target("Kite", "One", Some(1))
            },
            Target {
                season: Some(Season::new(2)),
                ..target("Kite", "Two", Some(1))
            },
            target("Kite", "Three", Some(3)),
        ]);
        let p = |rel: &str| {
            let path = Path::new(rel);
            let name = path.file_name().unwrap().to_str().unwrap();
            pair(&seasons, path, name).map(|(i, _)| i)
        };
        assert_eq!(p("Kite/Kite S2E01.ass"), Some(1));
        assert_eq!(p("Kite/Kite S1E01.ass"), Some(0));
        assert_eq!(p("Kite/Kite - 01.ass"), None);
        assert_eq!(p("Kite/Kite S5E03.ass"), Some(2));
    }
}
