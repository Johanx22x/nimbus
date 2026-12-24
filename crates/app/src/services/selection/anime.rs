// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a picked anime torrent, as the user chooses among them
//! (flows G3 and G4), without the screen.
//!
//! What a torrent's files become, by the rules of the library scanner
//! (`services::scan::video`), so that what is chosen here is what the
//! library will hold:
//!
//! - **Videos** (`.mkv`, `.webm`, `.mp4`, `.m4v`) are episodes. Each is
//!   numbered as the scanner numbers it (its name, else the season of the
//!   nearest folder, the torrent's own name included) and placed on the
//!   work's chain by the episode matcher, then compared with what the
//!   user has: on disk, watched, or the next one to watch.
//! - **Companions** (external subtitles and `.mka` audio) are nested under
//!   the video the scanner would pair them with (`scan::video::pair`), with
//!   their language and label read the same way. They follow their
//!   video: never chosen one by one. One the scanner would skip (too
//!   large, empty, past [`MAX_COMPANIONS`], or with no video to go with)
//!   is not playable.
//! - **Fonts** (`.ttf`, `.otf`, `.ttc`) are one unit, fetched whenever a
//!   video is.
//! - **Everything else** is listed as not playable and never chosen:
//!   other containers (`.avi`, `.ts`: M3 plays Matroska, `WebM` and MP4
//!   only), artwork, text, hidden files and files a download was still
//!   writing.
//!
//! Two modes:
//!
//! - **Download** ([`AnimeChoice::download`]) starts with the videos the
//!   library lacks: not on disk nor watched, one per episode (the highest
//!   version first), creditless openings and endings and previews left
//!   out. A video whose episodes cannot be placed is taken, as the user
//!   asked for this torrent.
//! - **Play** ([`AnimeChoice::play`]) is a single choice: one video, with
//!   its companions and the fonts. The wanted episode starts chosen, else
//!   the next one to watch, else the first not watched.
//!
//! Only names are known before the download; the container check runs on
//! the bytes later. Building the choice is linear in the number of files
//! but for pairing, which looks at the videos of one folder per companion,
//! as the scanner does; a change of selection is linear in the videos.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use domain::{
    download::{AnimeFile, FileRole},
    episode::{EpisodeNumber, Season},
    library::CompanionRole,
};
use parser::{
    anime::{self, Kind},
    episode_match::{Coverage, EpisodeMatch, ExtraKind, Status, match_release, status},
    languages::{self, Lang},
};
use torrent::metainfo::Metainfo;
use tracker::RemoteId;

use super::{extension, hidden};
use crate::services::{
    anime::{AnimeHoldings, Episodes},
    scan::video::{
        self, Class, FONTS, MAX_AUDIO_BYTES, MAX_COMPANIONS, MAX_SUBTITLE_BYTES, Target, Targets,
    },
};

/// Video containers M3 does not play (M3 plan, Q14).
pub(crate) const OTHER_VIDEOS: &[&str] = &[
    "avi", "ts", "m2ts", "mts", "ogm", "ogv", "wmv", "flv", "mov", "mpg", "mpeg", "vob", "rmvb",
    "3gp", "divx",
];

/// What the choice is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Videos to download, any number.
    Download,
    /// One video to play.
    Play,
}

/// A subtitle or audio file that goes with a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Companion {
    /// Its path inside the torrent, on one line, for display only.
    pub name: String,
    /// Its index into [`Metainfo::files`].
    pub file: usize,
    /// Its size.
    pub size: u64,
    /// Subtitles or audio.
    pub role: CompanionRole,
    /// Its language tag as the name writes it (`en`, `es-419`).
    pub tag: Option<String>,
    /// That tag read as a language, with its variant ("ES Latino").
    pub language: Option<Lang>,
    /// The rest of what its name says (`Signs`), if anything.
    pub label: Option<String>,
}

/// A video of the torrent: an episode, or an extra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Video {
    /// Its path inside the torrent, on one line, for display only.
    pub name: String,
    /// Its index into [`Metainfo::files`].
    pub file: usize,
    /// Its size.
    pub size: u64,
    /// What it holds, as its name says ("Creditless opening").
    pub kind: Kind,
    /// Its season, from its name or its folders.
    pub season: Option<Season>,
    /// Its version, 1 when the name gives none.
    pub version: u8,
    /// Its episodes on the work's chain.
    pub episodes: EpisodeMatch<RemoteId>,
    /// The reading taken: the one inside the release's chosen reading,
    /// else the first; `None` when nothing could be placed.
    pub reading: Option<Coverage<RemoteId>>,
    /// What the user has of that reading.
    pub status: Status,
    /// It is the episode after the tracker's progress of the page's
    /// entry, not yet watched: "Next".
    pub next: bool,
    /// Its subtitles and audio, in the torrent's order.
    pub companions: Vec<Companion>,
}

impl Video {
    /// The one episode it is of the page's entry, if it is one.
    #[must_use]
    pub fn episode_of(&self, entry: RemoteId) -> Option<EpisodeNumber> {
        single(self.reading.as_ref()?, entry)
    }

    /// The episode it is, on whichever entry, if it is one.
    #[must_use]
    pub fn episode(&self) -> Option<(RemoteId, EpisodeNumber)> {
        match self.reading.as_ref()? {
            Coverage::Episodes(spans) => match spans.as_slice() {
                [s] if s.episodes.is_single() => Some((s.entry, s.episodes.start())),
                _ => None,
            },
            Coverage::Extra(_) => None,
        }
    }

    /// The library has all of it, or it is watched.
    #[must_use]
    pub fn had(&self) -> bool {
        matches!(self.status, Status::Owned | Status::Watched)
    }

    /// Its size with its companions'.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.companions
            .iter()
            .fold(self.size, |b, c| b.saturating_add(c.size))
    }
}

/// The font files of the torrent, taken as one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fonts {
    /// Their indices into [`Metainfo::files`], in order.
    pub files: Vec<usize>,
    /// Their size together.
    pub size: u64,
}

/// Why a file is not playable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A video in a container M3 does not play.
    Container,
    /// A subtitle or audio file with no video to go with.
    Unpaired,
    /// A subtitle or audio file the scanner would skip: empty, too
    /// large, or past [`MAX_COMPANIONS`] for its video.
    Skipped,
    /// A hidden file, or one a download was still writing.
    Hidden,
    /// Not a video, subtitle, audio or font file.
    Other,
}

/// A file that is not playable: listed, never chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unplayable {
    /// Its path inside the torrent, on one line, for display only.
    pub name: String,
    /// Its index into [`Metainfo::files`].
    pub file: usize,
    /// Its size.
    pub size: u64,
    /// Why.
    pub why: Why,
    /// What a video in another container holds, as its name says.
    pub kind: Option<Kind>,
}

/// The videos, fonts and other files of a torrent, and which videos are
/// chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimeChoice {
    mode: Mode,
    videos: Vec<Video>,
    fonts: Option<Fonts>,
    unplayable: Vec<Unplayable>,
    chosen: Vec<bool>,
    /// Whether the page's chain places season numbers: only then does
    /// a reading's entry tell one season's episodes from another's.
    chain_known: bool,
}

/// What the files are matched for.
#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    /// The page's entry and its chain.
    pub episodes: &'a Episodes,
    /// What the user has of the chain.
    pub have: &'a AnimeHoldings,
    /// The reading the user chose for the release in the drawer, if any:
    /// a file read more than one way takes the reading inside it.
    pub release: Option<&'a Coverage<RemoteId>>,
}

impl AnimeChoice {
    /// The files of `metainfo` for a download, with the videos the
    /// library lacks chosen (see the [module](self)).
    #[must_use]
    pub fn download(metainfo: &Metainfo, context: Context<'_>) -> Self {
        let mut c = Self::build(metainfo, context, Mode::Download);
        // The first video of each reading, the highest version first,
        // stands for it; a second copy starts left out.
        let mut best: HashMap<Vec<Key>, usize> = HashMap::new();
        for (i, v) in c.videos.iter().enumerate() {
            if v.had() || !episode_kind(v.kind) {
                continue;
            }
            let Some(reading) = &v.reading else {
                c.chosen[i] = true;
                continue;
            };
            match best.entry(key(reading)) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(i);
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if v.version > c.videos[*slot.get()].version {
                        slot.insert(i);
                    }
                }
            }
        }
        for i in best.into_values() {
            c.chosen[i] = true;
        }
        c
    }

    /// The files of `metainfo` to play one video: `wanted`, an episode
    /// of the page's entry, starts chosen when the torrent has it; else
    /// the next one to watch; else the first not on disk nor watched;
    /// else the first video. Of several copies of the wanted or the next
    /// episode, the highest version.
    #[must_use]
    pub fn play(metainfo: &Metainfo, context: Context<'_>, wanted: Option<EpisodeNumber>) -> Self {
        let mut c = Self::build(metainfo, context, Mode::Play);
        let entry = context.episodes.target.id;
        // Of the copies of one episode, the highest version, the first
        // on a tie.
        let highest = |keep: &dyn Fn(&Video) -> bool| {
            c.videos
                .iter()
                .enumerate()
                .filter(|(_, v)| keep(v))
                .min_by_key(|(i, v)| (std::cmp::Reverse(v.version), *i))
                .map(|(i, _)| i)
        };
        let pick = wanted
            .and_then(|w| highest(&|v| v.episode_of(entry) == Some(w)))
            .or_else(|| highest(&|v| v.next))
            .or_else(|| {
                c.videos
                    .iter()
                    .position(|v| !v.had() && episode_kind(v.kind))
            })
            .or_else(|| (!c.videos.is_empty()).then_some(0));
        if let Some(i) = pick {
            c.chosen[i] = true;
        }
        c
    }

    fn build(metainfo: &Metainfo, context: Context<'_>, mode: Mode) -> Self {
        let mut videos: Vec<Video> = Vec::new();
        // Each video's folder and stem inside the torrent, for pairing.
        let mut places: Vec<(PathBuf, String)> = Vec::new();
        let mut companions: Vec<CompanionFile> = Vec::new();
        let mut fonts = Fonts::default();
        let mut unplayable = Vec::new();
        let root = metainfo.multi_file.then(|| PathBuf::from(&metainfo.name));
        for file in metainfo.files.iter().filter(|f| !f.pad) {
            let Some(last) = file.path.last() else {
                continue;
            };
            let rel: PathBuf = file.path.iter().collect();
            let name = domain::text::single_line(&file.path.join("/"));
            let mut other = |why, kind| {
                unplayable.push(Unplayable {
                    name: name.clone(),
                    file: file.index,
                    size: file.length,
                    why,
                    kind,
                });
            };
            if file.path.iter().any(|c| hidden(c)) || video::is_partial(last) {
                other(Why::Hidden, None);
                continue;
            }
            let ext = extension(last);
            match video::class(last) {
                Some(Class::Video) => {
                    let dir = rel.parent().unwrap_or(Path::new("")).to_owned();
                    let stem = video::stem(last).to_owned();
                    let folders = root.as_ref().map_or_else(|| dir.clone(), |r| r.join(&dir));
                    videos.push(episode(
                        &name,
                        file.index,
                        file.length,
                        &stem,
                        &folders,
                        context,
                    ));
                    places.push((dir, stem));
                }
                Some(Class::Companion(role)) => {
                    companions.push((rel, last.clone(), file.index, file.length, role));
                }
                Some(Class::Left) if ext.as_deref().is_some_and(|e| FONTS.contains(&e)) => {
                    fonts.files.push(file.index);
                    fonts.size = fonts.size.saturating_add(file.length);
                }
                _ if ext.as_deref().is_some_and(|e| OTHER_VIDEOS.contains(&e)) => {
                    other(Why::Container, Some(anime::parse(video::stem(last)).kind));
                }
                _ => other(Why::Other, None),
            }
        }
        attach(&mut videos, &places, companions, &mut unplayable);
        for v in &mut videos {
            v.companions.sort_by_key(|c| c.file);
        }
        unplayable.sort_by_key(|u| u.file);
        let chosen = vec![false; videos.len()];
        Self {
            mode,
            videos,
            fonts: (!fonts.files.is_empty()).then_some(fonts),
            unplayable,
            chosen,
            chain_known: !context.episodes.chain.cut_before
                && !context.episodes.chain.seasons.is_empty(),
        }
    }

    /// What the choice is for.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The videos, in the torrent's order, each with its companions.
    #[must_use]
    pub fn videos(&self) -> &[Video] {
        &self.videos
    }

    /// The fonts, if the torrent has any.
    #[must_use]
    pub fn fonts(&self) -> Option<&Fonts> {
        self.fonts.as_ref()
    }

    /// The files that are not playable, in the torrent's order.
    #[must_use]
    pub fn unplayable(&self) -> &[Unplayable] {
        &self.unplayable
    }

    /// Whether video `ix` is chosen.
    #[must_use]
    pub fn is_chosen(&self, ix: usize) -> bool {
        self.chosen.get(ix).copied().unwrap_or(false)
    }

    /// Whether the fonts are chosen: when any video is.
    #[must_use]
    pub fn fonts_chosen(&self) -> bool {
        self.fonts.is_some() && self.chosen.contains(&true)
    }

    /// Chooses video `ix`, or leaves it out. To play, choosing a video
    /// leaves the others out, and the chosen one cannot be left out: one
    /// is always chosen. Returns whether anything changed.
    pub fn set(&mut self, ix: usize, on: bool) -> bool {
        let Some(slot) = self.chosen.get(ix).copied() else {
            return false;
        };
        if slot == on {
            return false;
        }
        match self.mode {
            Mode::Download => self.chosen[ix] = on,
            Mode::Play if on => {
                self.chosen.fill(false);
                self.chosen[ix] = true;
            }
            Mode::Play => return false,
        }
        true
    }

    /// Flips video `ix`, as a click on its row does.
    pub fn toggle(&mut self, ix: usize) -> bool {
        let on = !self.is_chosen(ix);
        self.set(ix, on)
    }

    /// Chooses every video, to download; nothing to play.
    pub fn all(&mut self) {
        if self.mode == Mode::Download {
            self.chosen.fill(true);
        }
    }

    /// Leaves every video out, to download; nothing to play.
    pub fn none(&mut self) {
        if self.mode == Mode::Download {
            self.chosen.fill(false);
        }
    }

    /// How many videos are chosen: "N episodes".
    #[must_use]
    pub fn count(&self) -> usize {
        self.chosen.iter().filter(|c| **c).count()
    }

    /// The video chosen to play, if any.
    #[must_use]
    pub fn chosen_video(&self) -> Option<&Video> {
        let i = self.chosen.iter().position(|c| *c)?;
        self.videos.get(i)
    }

    /// The size of what is fetched: the chosen videos, their companions,
    /// and the fonts when any video is chosen.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let videos = self
            .videos
            .iter()
            .zip(&self.chosen)
            .filter(|(_, on)| **on)
            .fold(0u64, |b, (v, _)| b.saturating_add(v.bytes()));
        match &self.fonts {
            Some(f) if self.fonts_chosen() => videos.saturating_add(f.size),
            _ => videos,
        }
    }

    /// The torrent's files to fetch, as indices into [`Metainfo::files`],
    /// in order: the chosen videos, their companions, and the fonts when
    /// any video is chosen. What the engine is asked for.
    #[must_use]
    pub fn files(&self) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for (v, _) in self.videos.iter().zip(&self.chosen).filter(|(_, on)| **on) {
            out.push(v.file);
            out.extend(v.companions.iter().map(|c| c.file));
        }
        if self.fonts_chosen()
            && let Some(f) = &self.fonts
        {
            out.extend(&f.files);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// What Play streams: the chosen video, the files that go with it, and
/// the fonts. The playback service opens `video` of the started
/// download and gives mpv the companions beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFiles {
    /// The video's index into [`Metainfo::files`].
    pub video: usize,
    /// The episode it is of the page's entry, if it is one.
    pub episode: Option<EpisodeNumber>,
    /// Its subtitles and audio, in the torrent's order.
    pub companions: Vec<Companion>,
    /// The font files, by index into [`Metainfo::files`].
    pub fonts: Vec<usize>,
}

impl AnimeChoice {
    /// The files Play streams: the first chosen video, its companions
    /// and the fonts; `None` when no video is chosen. `entry` is the
    /// page's entry, for the episode number.
    #[must_use]
    pub fn stream_files(&self, entry: RemoteId) -> Option<StreamFiles> {
        let v = self.chosen_video()?;
        Some(StreamFiles {
            video: v.file,
            episode: v.episode_of(entry),
            companions: v.companions.clone(),
            fonts: self
                .fonts
                .as_ref()
                .map_or_else(Vec::new, |f| f.files.clone()),
        })
    }

    /// What the download records of each file it fetches ([`Self::files`]),
    /// by index: a video's role, and the season and episodes of its
    /// reading when that is regular episodes of one entry, so placement
    /// names an absolute number by the season it maps to; a companion's
    /// role and its video; a font's role.
    #[must_use]
    pub fn records(&self) -> BTreeMap<usize, AnimeFile> {
        let mut out = BTreeMap::new();
        for (v, _) in self.videos.iter().zip(&self.chosen).filter(|(_, on)| **on) {
            let (season, episodes) = match &v.reading {
                Some(Coverage::Episodes(spans)) => match spans.as_slice() {
                    [s] => (s.season.or(v.season), Some(s.episodes)),
                    _ => (v.season, None),
                },
                _ => (v.season, None),
            };
            out.insert(
                v.file,
                AnimeFile {
                    role: FileRole::Video,
                    companion_of: None,
                    season,
                    episodes,
                },
            );
            let of = u32::try_from(v.file).ok();
            for c in &v.companions {
                let role = match c.role {
                    CompanionRole::Subtitle => FileRole::Subtitle,
                    CompanionRole::Audio => FileRole::Audio,
                };
                out.insert(
                    c.file,
                    AnimeFile {
                        role,
                        companion_of: of,
                        season: None,
                        episodes: None,
                    },
                );
            }
        }
        if self.fonts_chosen()
            && let Some(f) = &self.fonts
        {
            for &file in &f.files {
                out.insert(
                    file,
                    AnimeFile {
                        role: FileRole::Font,
                        companion_of: None,
                        season: None,
                        episodes: None,
                    },
                );
            }
        }
        out
    }

    /// The tracker entry each chosen video is regular episodes of, by
    /// index, as the match read it on the season chain: a video of the
    /// second season in a batch picked from the first season's page is
    /// the second season's. The download records it so that each entry's
    /// page finds its own episodes in the stream cache. Empty with no
    /// chain known from its start: every video then reads as the page's
    /// own entry, whatever season it names, and naming that would file
    /// another season's episodes under it.
    #[must_use]
    pub fn entries(&self) -> BTreeMap<usize, RemoteId> {
        if !self.chain_known {
            return BTreeMap::new();
        }
        self.videos
            .iter()
            .zip(&self.chosen)
            .filter(|(_, on)| **on)
            .filter_map(|(v, _)| match &v.reading {
                Some(Coverage::Episodes(spans)) => match spans.as_slice() {
                    [s] => Some((v.file, s.entry)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }
}

/// A companion found in a torrent: its path, name, index, size and role.
type CompanionFile = (PathBuf, String, usize, u64, CompanionRole);

/// Pairs each companion with its video as the scanner does
/// (`scan::video::pair`), keeping the scanner's caps; the others go to
/// `unplayable`. `places` holds each video's folder and stem. As in the
/// scanner, every subtitle file is paired before the audio files, so the
/// same ones are past [`MAX_COMPANIONS`].
fn attach(
    videos: &mut [Video],
    places: &[(PathBuf, String)],
    mut companions: Vec<CompanionFile>,
    unplayable: &mut Vec<Unplayable>,
) {
    companions.sort_by_key(|c| c.4 != CompanionRole::Subtitle);
    let targets = Targets::new(
        places
            .iter()
            .zip(videos.iter())
            .map(|((dir, stem), v)| {
                let (number, season) = video::video_numbers(stem, dir);
                Target {
                    dir,
                    stem,
                    number,
                    season: season.or(v.season),
                }
            })
            .collect(),
    );
    let paired: Vec<_> = companions
        .into_iter()
        .map(|(rel, name, index, size, role)| {
            let to = video::pair(&targets, &rel, &name)
                .map(|(i, suffix)| (i, video::language_and_label(suffix)));
            (rel, index, size, role, to)
        })
        .collect();
    drop(targets);
    for (rel, index, size, role, to) in paired {
        let name = domain::text::single_line(&platform::path::slashed(&rel));
        let cap = match role {
            CompanionRole::Subtitle => MAX_SUBTITLE_BYTES,
            CompanionRole::Audio => MAX_AUDIO_BYTES,
        };
        let why = match &to {
            None => Some(Why::Unpaired),
            Some(_) if size == 0 || size > cap => Some(Why::Skipped),
            Some((i, _)) if videos[*i].companions.len() >= MAX_COMPANIONS => Some(Why::Skipped),
            Some(_) => None,
        };
        if let Some(why) = why {
            unplayable.push(Unplayable {
                name,
                file: index,
                size,
                why,
                kind: None,
            });
            continue;
        }
        let Some((i, (tag, label))) = to else {
            continue;
        };
        videos[i].companions.push(Companion {
            name,
            file: index,
            size,
            role,
            language: tag.as_deref().and_then(languages::from_tag),
            tag,
            label,
        });
    }
}

/// A video at `name`, of `size`, whose stem is `stem` in the folders
/// `folders` (the torrent's name first when it has a folder), read and
/// placed for `context`.
fn episode(
    name: &str,
    file: usize,
    size: u64,
    stem: &str,
    folders: &Path,
    context: Context<'_>,
) -> Video {
    let (_, season) = video::video_numbers(stem, folders);
    let mut parsed = anime::parse(stem);
    if parsed.season.is_none()
        && let Some(s) = season
    {
        parsed.season = Some(anime::Season {
            start: s.get(),
            end: s.get(),
            confidence: parser::manga::Confidence::Medium,
        });
    }
    let on = context.episodes;
    let mut episodes = match_release(&parsed, &on.target, &on.chain);
    let mut reading = pick(&episodes, context.release);
    // Numbered within a season the name and folders do not say: read
    // again in the season of the release's reading.
    if let Some(release) = context.release
        && !reading.as_ref().is_some_and(|r| inside(r, release))
        && parsed.season.is_none()
        && let Some(s) = one_season(release)
    {
        let mut again = parsed.clone();
        again.season = Some(anime::Season {
            start: s.get(),
            end: s.get(),
            confidence: parser::manga::Confidence::Low,
        });
        let other = match_release(&again, &on.target, &on.chain);
        if let Some(r) = other.readings().iter().find(|r| inside(r, release)) {
            reading = Some(r.clone());
            episodes = other;
        }
    }
    let status = reading
        .as_ref()
        .map_or(Status::Unknown, |r| status(r, &context.have.entries));
    let target = on.target.id;
    let next = status != Status::Watched
        && reading
            .as_ref()
            .and_then(|r| single(r, target))
            .is_some_and(|e| {
                EpisodeNumber::whole(context.have.watched(target).saturating_add(1)) == Some(e)
            });
    Video {
        name: name.to_owned(),
        file,
        size,
        kind: parsed.kind,
        season: parsed.season.map(|s| Season::new(s.start)),
        version: episodes.version(),
        episodes,
        reading,
        status,
        next,
        companions: Vec::new(),
    }
}

/// The reading of `m` inside `release`, else its first.
fn pick(
    m: &EpisodeMatch<RemoteId>,
    release: Option<&Coverage<RemoteId>>,
) -> Option<Coverage<RemoteId>> {
    release
        .and_then(|rel| m.readings().iter().find(|r| inside(r, rel)))
        .or_else(|| m.best())
        .cloned()
}

/// Whether every episode of `reading` lies inside `release`.
fn inside(reading: &Coverage<RemoteId>, release: &Coverage<RemoteId>) -> bool {
    match (reading, release) {
        (Coverage::Episodes(spans), Coverage::Episodes(outer)) => spans.iter().all(|s| {
            outer.iter().any(|o| {
                o.entry == s.entry
                    && o.episodes.start() <= s.episodes.start()
                    && s.episodes.end() <= o.episodes.end()
            })
        }),
        // An extra has one reading, and no season to read it again in.
        _ => false,
    }
}

/// The season of a reading on one entry only, if it gives one.
fn one_season(coverage: &Coverage<RemoteId>) -> Option<Season> {
    match coverage {
        Coverage::Episodes(spans) => match spans.as_slice() {
            [s] => s.season,
            _ => None,
        },
        Coverage::Extra(_) => None,
    }
}

/// The one episode `coverage` is of `entry`, if it is one.
fn single(coverage: &Coverage<RemoteId>, entry: RemoteId) -> Option<EpisodeNumber> {
    match coverage {
        Coverage::Episodes(spans) => match spans.as_slice() {
            [s] if s.entry == entry && s.episodes.is_single() => Some(s.episodes.start()),
            _ => None,
        },
        Coverage::Extra(_) => None,
    }
}

/// Whether a video of `kind` is something the library keeps as an
/// episode or extra: creditless openings and endings and previews are
/// not chosen to download by themselves.
fn episode_kind(kind: Kind) -> bool {
    !matches!(
        kind,
        Kind::CreditlessOpening | Kind::CreditlessEnding | Kind::Preview
    )
}

/// What a reading covers, as a key: per span or extra, its entry, a tag,
/// and its first and last episode in thousandths.
type Key = (u64, u8, u32, u32);

fn key(coverage: &Coverage<RemoteId>) -> Vec<Key> {
    let t = |n: EpisodeNumber| n.number().thousandths();
    match coverage {
        Coverage::Episodes(spans) => spans
            .iter()
            .map(|s| (s.entry.0, 0, t(s.episodes.start()), t(s.episodes.end())))
            .collect(),
        Coverage::Extra(e) => {
            let (lo, hi) = e
                .episodes
                .map_or((u32::MAX, u32::MAX), |r| (t(r.start()), t(r.end())));
            let kind = match e.kind {
                ExtraKind::Special => 1,
                ExtraKind::Ova => 2,
                ExtraKind::Movie => 3,
                ExtraKind::Recap => 4,
                ExtraKind::Interstitial => 5,
                ExtraKind::Prologue => 6,
            };
            vec![(e.entry.0, kind, lo, hi)]
        }
    }
}

#[cfg(test)]
mod tests;
