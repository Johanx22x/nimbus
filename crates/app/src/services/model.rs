// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the workers hand the UI: the local library as storage holds it,
//! and the user's lists as the tracker last showed them. Both are
//! immutable snapshots, replaced whole.

use std::{collections::BTreeMap, path::PathBuf};

use domain::{
    library::Work,
    progress::WorkProgress,
    tracker::{TrackerKey, TrackerLink},
};
use storage::Store;
use tracker::{ListEntry, MediaKind};

/// The hosts a cover kept with a link may be on when it is read back:
/// the default tracker's, which the cover fetcher allows (`shell.rs`);
/// in tests, the fake tracker's.
#[cfg(not(test))]
const LINK_COVER_HOSTS: &[&str] = tracker::DEFAULT_IMAGE_HOSTS;
#[cfg(test)]
const LINK_COVER_HOSTS: &[&str] = &[tracker::fake::IMAGE_HOST];

/// One local work with what the library screen shows of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalWork {
    /// The stored work.
    pub work: Work,
    /// Its reading progress.
    pub progress: WorkProgress,
    /// Its link to the tracker, if any.
    pub link: Option<TrackerLink>,
    /// The first chapter on disk, absolute: its first page is the cover.
    pub cover: Option<PathBuf>,
    /// The tracker's cover of the entry it is linked to, as kept with the
    /// link ([`storage::Store::link_covers`]): shown when the entry is
    /// not in the lists the app holds.
    pub link_cover: Option<tracker::ImageUrl>,
    /// When its newest file on disk was last modified: when it was added
    /// to the folders, as far as the files tell.
    pub added: Option<domain::time::Timestamp>,
}

/// The local library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalSnapshot {
    /// Works present on disk, by title.
    pub works: Vec<LocalWork>,
}

/// The user's lists on the tracker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteSnapshot {
    /// Every entry of both kinds.
    pub entries: Vec<ListEntry>,
    /// The user's own list names, by kind, in the tracker's order.
    pub custom_lists: BTreeMap<MediaKind, Vec<String>>,
    /// The account the lists were read for, so a list edit built from
    /// them goes to that account only.
    pub owner: Option<tracker::UserId>,
    /// The language the signed-in account shows titles in, `None` when it
    /// did not say (shown in the default order). The services set it from
    /// the session ([`super::Services::title_language`]) on every event, so
    /// it follows a sign-in, a sign-out or another account even when no
    /// lists could be read; the worker leaves it `None`.
    pub title_language: Option<tracker::TitleLanguage>,
}

impl RemoteSnapshot {
    /// Replaces the entry for the same work, or adds it.
    pub fn upsert(&mut self, entry: ListEntry) {
        self.entries
            .retain(|e| !(e.media.kind == entry.media.kind && e.media.id == entry.media.id));
        self.entries.push(entry);
    }
}

/// Reads the local snapshot. Blocking: call it off the UI thread.
///
/// # Errors
///
/// Database errors.
pub fn load_local(store: &Store, tracker: Option<&TrackerKey>) -> storage::Result<LocalSnapshot> {
    let folders: BTreeMap<_, _> = store
        .folders()?
        .into_iter()
        .map(|f| (f.id, f.path))
        .collect();
    // Checked again as read, against the hosts the cover fetcher allows.
    let mut link_covers: BTreeMap<_, _> = match tracker {
        Some(key) => store
            .link_covers(key)?
            .into_iter()
            .filter_map(|(work, raw)| {
                Some((work, tracker::ImageUrl::parse(&raw, LINK_COVER_HOSTS)?))
            })
            .collect(),
        None => BTreeMap::new(),
    };
    let mut works = Vec::new();
    for work in store.works(None)? {
        let progress = store.work_progress(work.id)?;
        let link = match tracker {
            Some(key) => store.link(work.id, key)?,
            None => None,
        };
        let chapters = store.chapters(work.id)?;
        let cover = chapters.first().and_then(|c| {
            folders
                .get(&work.folder)
                .map(|root| root.join(&c.file.path))
        });
        let added = chapters.iter().map(|c| c.file.modified).max();
        let link_cover = link.as_ref().and_then(|_| link_covers.remove(&work.id));
        works.push(LocalWork {
            work,
            progress,
            link,
            cover,
            link_cover,
            added,
        });
    }
    Ok(LocalSnapshot { works })
}

/// One chapter on the detail screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterRow {
    /// The stored chapter.
    pub chapter: domain::library::Chapter,
    /// Its volume number, if any.
    pub volume: Option<domain::library::Number>,
    /// Its reading progress, if it was opened.
    pub progress: Option<domain::progress::ChapterProgress>,
}

/// Where playback of each of `rows` stopped, by chapter: those of an
/// anime work that were ever played or marked.
///
/// # Errors
///
/// Database errors.
pub fn load_episode_progress(
    store: &Store,
    rows: &[ChapterRow],
) -> storage::Result<BTreeMap<domain::ids::ChapterId, domain::playback::EpisodeProgress>> {
    let mut out = BTreeMap::new();
    for r in rows {
        if let Some(p) = store.episode_progress(r.chapter.id)? {
            out.insert(r.chapter.id, p);
        }
    }
    Ok(out)
}

/// An episode in the stream cache, with what goes with it to play it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedEpisode {
    /// The cached download.
    pub download: domain::ids::DownloadId,
    /// The video's index in its torrent.
    pub file: u32,
    /// The episode its name gives.
    pub number: u32,
    /// Where its playback stopped and whether it was watched.
    pub playback: Option<domain::playback::EpisodeProgress>,
    /// The subtitle and audio files beside the video.
    pub companions: Vec<crate::services::playback::StreamedCompanion>,
}

/// The episodes kept in the stream cache for the tracker's entry
/// `remote`: each video selected of the cached downloads whose name
/// gives one whole episode of that entry, with where its playback
/// stopped. A video is an episode of the entry the file selection
/// matched it to on the season chain ([`storage::Store::download_entries`]),
/// else of the entry its download was picked for: a batch of two
/// seasons shows each season's episodes on its own page only, and
/// episode 4 of one is never episode 4 of the other. A download that
/// cannot be read is left out.
#[must_use]
pub fn load_cached(store: &Store, remote: tracker::RemoteId) -> Vec<CachedEpisode> {
    use domain::download::{DownloadPurpose, FileRole};
    use domain::library::CompanionRole;
    let id = crate::services::convert::to_domain_remote(remote);
    let downloads = match store.downloads() {
        Ok(all) => all
            .into_iter()
            .filter(|d| d.purpose == DownloadPurpose::Cache)
            .filter_map(|d| Some((d.id, d.target?.remote_id == id)))
            .collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("cannot read the downloads: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for (download, picked_for) in downloads {
        let entries: std::collections::HashMap<u32, domain::tracker::RemoteId> =
            match store.download_entries(download) {
                Ok(entries) => entries.into_iter().collect(),
                Err(e) => {
                    tracing::warn!("cannot read the entries of {download}: {e}");
                    continue;
                }
            };
        if !picked_for && !entries.values().any(|e| *e == id) {
            continue;
        }
        let files = match store.download_files(download) {
            Ok(files) => files,
            Err(e) => {
                tracing::warn!("cannot read the files of {download}: {e}");
                continue;
            }
        };
        // Each video's companions, in one pass over the files.
        let mut companions: std::collections::HashMap<
            u32,
            Vec<crate::services::playback::StreamedCompanion>,
        > = std::collections::HashMap::new();
        for c in files.iter().filter(|c| c.selected) {
            let Some(a) = c.anime else {
                continue;
            };
            let role = match a.role {
                FileRole::Subtitle => CompanionRole::Subtitle,
                FileRole::Audio => CompanionRole::Audio,
                _ => continue,
            };
            if let Some(video) = a.companion_of {
                companions.entry(video).or_default().push(
                    crate::services::playback::StreamedCompanion {
                        file: usize::try_from(c.index).unwrap_or(usize::MAX),
                        role,
                        language: None,
                        label: None,
                    },
                );
            }
        }
        for f in files.iter().filter(|f| f.selected) {
            let Some(anime) = f.anime.filter(|a| a.role == FileRole::Video) else {
                continue;
            };
            if !entries.get(&f.index).map_or(picked_for, |e| *e == id) {
                continue;
            }
            let Some(range) = anime.episodes.filter(|r| r.is_single()) else {
                continue;
            };
            let n = range.start().number();
            if domain::library::Number::whole(n.floor()) != Some(n) {
                continue;
            }
            out.push(CachedEpisode {
                download,
                file: f.index,
                number: n.floor(),
                playback: f.playback,
                companions: companions.remove(&f.index).unwrap_or_default(),
            });
        }
    }
    out
}

/// What a streamed video is, as its download's records say: the
/// tracker entry it is an episode of and that episode's number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamedEpisode {
    /// The tracker the download was picked on.
    pub tracker: domain::tracker::TrackerKey,
    /// The entry: the one the file selection recorded for the video,
    /// else the one the download was picked for.
    pub entry: domain::tracker::RemoteId,
    /// The single whole episode the video's name gives, never 0.
    pub number: u32,
    /// The local work the download is for, if any.
    pub work: Option<domain::ids::WorkId>,
}

/// Video `file` of `download` as a [`StreamedEpisode`]; `None` for a
/// download picked for no entry, or a file that is not a selected video
/// naming one whole episode.
///
/// # Errors
///
/// Database errors.
pub fn streamed_episode(
    store: &Store,
    download: domain::ids::DownloadId,
    file: u32,
) -> storage::Result<Option<StreamedEpisode>> {
    use domain::download::FileRole;
    let Some(d) = store.download(download)? else {
        return Ok(None);
    };
    let Some(target) = d.target else {
        return Ok(None);
    };
    let Some(range) = store
        .download_files(download)?
        .into_iter()
        .find(|f| f.index == file && f.selected)
        .and_then(|f| f.anime)
        .filter(|a| a.role == FileRole::Video)
        .and_then(|a| a.episodes)
        .filter(|r| r.is_single())
    else {
        return Ok(None);
    };
    let n = range.start().number();
    if domain::library::Number::whole(n.floor()) != Some(n) || n.floor() == 0 {
        return Ok(None);
    }
    let entry = store
        .download_entries(download)?
        .into_iter()
        .find(|(index, _)| *index == file)
        .map_or(target.remote_id, |(_, e)| e);
    Ok(Some(StreamedEpisode {
        tracker: target.tracker,
        entry,
        number: n.floor(),
        work: d.work,
    }))
}

/// A work's chapters on disk, in reading order.
///
/// # Errors
///
/// Database errors.
pub fn load_chapters(store: &Store, work: domain::ids::WorkId) -> storage::Result<Vec<ChapterRow>> {
    let volumes: BTreeMap<_, _> = store
        .volumes(work)?
        .into_iter()
        .map(|v| (v.id, v.number))
        .collect();
    store
        .chapters(work)?
        .into_iter()
        .map(|chapter| {
            Ok(ChapterRow {
                volume: chapter.volume.and_then(|v| volumes.get(&v).copied()),
                progress: store.progress(chapter.id)?,
                chapter,
            })
        })
        .collect()
}
