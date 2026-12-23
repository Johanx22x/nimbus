// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The episodes of an anime download, as the Downloads screen offers
//! them (M3 plan, flow G10): which episodes it covers, which one Play
//! starts, and what goes with it.
//!
//! - **Episodes** are the selected videos of the download, in episode
//!   order; extras (no episode number) come after them.
//! - **Companions** are the subtitle and audio files stored as going
//!   with a video ([`AnimeFile::companion_of`]), with their language
//!   and label read from their names as the scanner reads them.
//! - **In the library**: a video placed there whose chapter the scan
//!   found plays as that chapter, with the chapter's progress, since a
//!   placed file's playback moves to it
//!   ([`storage::Store::download_set_work`]).
//! - **Next**: Play starts the first episode not watched, or the first
//!   one when every episode was watched.

use std::path::{Path, PathBuf};

use domain::download::{AnimeFile, DownloadFile, FileRole, FileStatus};
use domain::episode::{EpisodeRange, Season};
use domain::ids::{ChapterId, DownloadId};
use domain::library::{CompanionRole, MediaKind};
use domain::playback::EpisodeProgress;

use super::{DownloadError, DownloadService};
use crate::services::playback::StreamedCompanion;
use crate::services::scan::video;

/// A chapter of the download's work in the library: where its file is,
/// relative to its library folder, and its progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEpisode {
    /// The chapter.
    pub chapter: ChapterId,
    /// Its file, relative to the library folder.
    pub path: PathBuf,
    /// Its progress, if it was ever played or marked.
    pub progress: Option<EpisodeProgress>,
}

/// One video of an anime download that can be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeFile {
    /// Its index in the torrent.
    pub file: u32,
    /// The episodes its name gives, if any.
    pub episodes: Option<EpisodeRange>,
    /// The season its name gives, if any.
    pub season: Option<Season>,
    /// The subtitles and audio that go with it.
    pub companions: Vec<StreamedCompanion>,
    /// Where playback of it got to: its chapter's when it has one, else
    /// its own.
    pub progress: Option<EpisodeProgress>,
    /// Its chapter in the library, when it was placed and scanned.
    pub chapter: Option<ChapterId>,
}

impl EpisodeFile {
    /// Whether it was watched.
    #[must_use]
    pub fn watched(&self) -> bool {
        self.progress.is_some_and(|p| p.watched.is_some())
    }
}

/// The playable videos of an anime download, in episode order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Episodes {
    /// Its videos.
    pub files: Vec<EpisodeFile>,
}

impl Episodes {
    /// The episodes of a download whose files are `files`, with the
    /// chapters of its work in the library folder it was placed into.
    #[must_use]
    pub fn of(files: &[DownloadFile], library: &[LibraryEpisode]) -> Self {
        let mut out: Vec<EpisodeFile> = files
            .iter()
            .filter(|f| f.selected && role(f) == Some(FileRole::Video))
            .map(|v| {
                let anime = v.anime.unwrap_or(AnimeFile {
                    role: FileRole::Video,
                    companion_of: None,
                    season: None,
                    episodes: None,
                });
                let chapter = (v.status == FileStatus::Placed)
                    .then_some(v.placed.as_ref())
                    .flatten()
                    .and_then(|p| library.iter().find(|l| l.path == p.path));
                EpisodeFile {
                    file: v.index,
                    episodes: anime.episodes,
                    season: anime.season,
                    companions: companions(v, files),
                    progress: chapter.map_or_else(|| v.playback, |c| c.progress),
                    chapter: chapter.map(|c| c.chapter),
                }
            })
            .collect();
        out.sort_by_key(|f| {
            (
                f.episodes.is_none(),
                f.season,
                f.episodes.map(EpisodeRange::start),
                f.file,
            )
        });
        Self { files: out }
    }

    /// The episodes it covers, first to last, when its names give any.
    #[must_use]
    pub fn coverage(&self) -> Option<EpisodeRange> {
        let mut ranges = self.files.iter().filter_map(|f| f.episodes);
        let first = ranges.next()?;
        let (start, end) = ranges.fold((first.start(), first.end()), |(s, e), r| {
            (s.min(r.start()), e.max(r.end()))
        });
        EpisodeRange::new(start, end)
    }

    /// Whether it has videos and every one was watched.
    #[must_use]
    pub fn watched(&self) -> bool {
        !self.files.is_empty() && self.files.iter().all(EpisodeFile::watched)
    }

    /// The video Play starts: the first not watched of those it can
    /// play, or the first of them when all were. `streams` says whether
    /// the engine still holds the files: without, only videos with a
    /// chapter in the library play.
    #[must_use]
    pub fn next(&self, streams: bool) -> Option<&EpisodeFile> {
        let mut playable = self
            .files
            .iter()
            .filter(|f| streams || f.chapter.is_some())
            .peekable();
        let first = playable.peek().copied();
        playable.find(|f| !f.watched()).or(first)
    }
}

/// What the file is, as stored.
fn role(file: &DownloadFile) -> Option<FileRole> {
    file.anime.map(|a| a.role)
}

/// The subtitles and audio stored as going with `video`, selected, in
/// torrent order.
fn companions(video: &DownloadFile, files: &[DownloadFile]) -> Vec<StreamedCompanion> {
    let video_name = file_name(&video.rel_path);
    files
        .iter()
        .filter(|f| f.selected)
        .filter_map(|f| {
            let anime = f.anime?;
            let role = match anime.role {
                FileRole::Subtitle => CompanionRole::Subtitle,
                FileRole::Audio => CompanionRole::Audio,
                _ => return None,
            };
            if anime.companion_of != Some(video.index) {
                return None;
            }
            let (language, label) =
                video::language_and_label(suffix(&video_name, &file_name(&f.rel_path)));
            Some(StreamedCompanion {
                file: usize::try_from(f.index).ok()?,
                role,
                language,
                label,
            })
        })
        .collect()
}

/// The last part of a path, as text.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// The part of a companion's name its video's does not say: `en` in
/// `Episode 01.en.ass` beside `Episode 01.mkv`; its whole stem when it
/// is not named after its video.
fn suffix<'a>(video: &str, companion: &'a str) -> &'a str {
    let stem = video::stem(companion);
    stem.strip_prefix(video::stem(video))
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(stem)
}

impl DownloadService {
    /// The playable episodes of download `id`: none for a manga
    /// download, or one with no files known yet.
    ///
    /// # Errors
    ///
    /// [`DownloadError::NotFound`] for no such download; the database
    /// failing.
    pub fn episodes(&self, id: DownloadId) -> Result<Episodes, DownloadError> {
        let download = self.store.download(id)?.ok_or(DownloadError::NotFound)?;
        if download.kind != MediaKind::Anime {
            return Ok(Episodes::default());
        }
        let files = self.store.download_files(id)?;
        let placed: Vec<&Path> = files
            .iter()
            .filter(|f| f.status == FileStatus::Placed)
            .filter_map(|f| f.placed.as_ref().map(|p| p.path.as_path()))
            .collect();
        let work = match (download.work, &download.library_root) {
            (Some(work), Some(root)) if !placed.is_empty() => {
                // Only a work of the folder the files were placed into: a
                // chapter's path is relative to its own folder, as
                // `storage::Store::download_set_work` matches them.
                let folder = self.store.work(work)?.map(|w| w.folder);
                let same = self
                    .store
                    .folders()?
                    .iter()
                    .any(|f| Some(f.id) == folder && f.path == *root);
                same.then_some(work)
            }
            _ => None,
        };
        let library = match work {
            // Only the chapters on disk.
            Some(work) => self
                .store
                .chapters(work)?
                .into_iter()
                .filter(|c| placed.contains(&c.file.path.as_path()))
                .map(|c| {
                    Ok(LibraryEpisode {
                        progress: self.store.episode_progress(c.id)?,
                        chapter: c.id,
                        path: c.file.path,
                    })
                })
                .collect::<Result<Vec<_>, DownloadError>>()?,
            None => Vec::new(),
        };
        Ok(Episodes::of(&files, &library))
    }
}

#[cfg(test)]
mod tests;
