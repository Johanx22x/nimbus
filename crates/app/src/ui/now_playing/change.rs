// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What Change in the Now playing bar opens: the release list of the
//! episode shown, by hand, so another release of it can play instead.
//!
//! The episode is known from what plays, whatever started it:
//!
//! - **A library file**: its chapter's work, and the chapter's number as
//!   the episode. The work needs an entry on the tracker.
//! - **A stream**: the download's records, which outlive the session.
//!   The video is the file playing, or, while it loads or when it failed,
//!   the download's only video. The entry is the one recorded for that
//!   video, else the one the download was picked for; the episode is the
//!   single episode its name gives.
//!
//! When either cannot be known there is no Change. A stream picked from
//! a release list in this session uses that list instead
//! ([`crate::ui::root::AppRoot`] keeps it).

use domain::download::{DownloadFile, FileRole};
use domain::episode::EpisodeNumber;
use domain::ids::{ChapterId, DownloadId};
use domain::library::MediaKind;

use crate::nav::WorkKey;
use crate::services::{Services, convert, library, playback::Episode};
use crate::ui::find_episodes::OpenFindEpisodes;

/// What plays, or is on its way, as Change knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    /// A stream of `download`: its video `file` once it plays, `None`
    /// while it loads or when it failed.
    Stream {
        /// The download.
        download: DownloadId,
        /// The video's index in the torrent, when known.
        file: Option<u32>,
    },
    /// A library file.
    Chapter(ChapterId),
}

impl Target {
    /// The episode that plays.
    #[must_use]
    pub const fn of(episode: Episode) -> Self {
        match episode {
            Episode::Chapter(chapter) => Self::Chapter(chapter),
            Episode::Streamed { download, file } => Self::Stream {
                download,
                file: Some(file),
            },
        }
    }

    /// A stream of `download` on its way, or that failed.
    #[must_use]
    pub const fn stream(download: DownloadId) -> Self {
        Self::Stream {
            download,
            file: None,
        }
    }

    /// The download of a stream.
    #[must_use]
    pub const fn download(self) -> Option<DownloadId> {
        match self {
            Self::Stream { download, .. } => Some(download),
            Self::Chapter(_) => None,
        }
    }
}

/// What the bar may show Change for now: a failed Play's stream, a
/// stream on its way, what plays. It shows one of them.
#[must_use]
pub fn shown(s: &Services) -> Vec<Target> {
    let failed = s
        .play_failure()
        .and_then(|(_, asked)| asked?.stream)
        .map(Target::stream);
    let now = s.now_playing();
    let loading = now
        .and_then(|n| n.loading.as_ref())
        .map(|l| Target::stream(l.download));
    let plays = now.and_then(|n| n.episode).map(Target::of);
    let mut out: Vec<Target> = Vec::with_capacity(3);
    for t in [failed, loading, plays].into_iter().flatten() {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// The release list for `target`, by hand, as the [module](self) says;
/// `None` when its work or its episode cannot be known.
#[must_use]
pub fn release_list(target: Target, s: &Services) -> Option<OpenFindEpisodes> {
    let mut open = match target {
        Target::Chapter(chapter) => chapter_list(chapter, s),
        Target::Stream { download, file } => stream_list(download, file, s),
    }?;
    open.unsure = false;
    open.auto = None;
    open.from = None;
    Some(open)
}

/// The list for a library file: its work's, at its number.
fn chapter_list(chapter: ChapterId, s: &Services) -> Option<OpenFindEpisodes> {
    let chapter = s
        .store()?
        .chapter(chapter)
        .inspect_err(|e| tracing::debug!("cannot read chapter {chapter}: {e}"))
        .ok()??;
    let number = chapter.number?;
    let item = library::find(s.local(), s.remote(), WorkKey::Local(chapter.work))?;
    let mut open = crate::ui::work::find_episodes_request(&item, s)?;
    open.episode = Some(EpisodeNumber::new(number));
    Some(open)
}

/// The list for video `file` of `download`, or its only video.
fn stream_list(download: DownloadId, file: Option<u32>, s: &Services) -> Option<OpenFindEpisodes> {
    let store = s.store()?;
    let d = store
        .download(download)
        .inspect_err(|e| tracing::debug!("cannot read download {download}: {e}"))
        .ok()??;
    if d.kind != MediaKind::Anime {
        return None;
    }
    let files = store.download_files(download).ok()?;
    let video = video(&files, file)?;
    let episodes = video.anime?.episodes.filter(|r| r.is_single())?;
    let entry = store
        .download_entries(download)
        .ok()?
        .into_iter()
        .find(|(index, _)| *index == video.index)
        .map(|(_, entry)| entry)
        .or_else(|| d.target.map(|t| t.remote_id))?;
    let key = tracker::sync::WorkKey {
        kind: tracker::MediaKind::Anime,
        id: convert::to_remote_id(&entry)?,
    };
    let listed = library::find(s.local(), s.remote(), WorkKey::Remote(key))
        .and_then(|item| crate::ui::work::find_episodes_request(&item, s));
    let mut open = match listed {
        Some(open) => open,
        // An entry neither listed nor linked: its titles kept on disk.
        None => OpenFindEpisodes {
            title: d.work_title.unwrap_or(d.name),
            titles: s.match_titles(key)?,
            local: d.work,
            remote: Some(key),
            format: None,
            episodes: None,
            episode: None,
            unsure: false,
            auto: None,
            from: None,
        },
    };
    open.episode = Some(episodes.start());
    Some(open)
}

/// The selected video `file` of `files`; with no file, the only one.
fn video(files: &[DownloadFile], file: Option<u32>) -> Option<&DownloadFile> {
    let mut videos = files
        .iter()
        .filter(|f| f.selected && f.anime.is_some_and(|a| a.role == FileRole::Video));
    if let Some(index) = file {
        return videos.find(|f| f.index == index);
    }
    let only = videos.next()?;
    videos.next().is_none().then_some(only)
}
