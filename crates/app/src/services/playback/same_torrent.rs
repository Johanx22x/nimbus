// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The next episode from the torrent the episode playing streams from
//! (ADR 0038, 2026-12-24): a batch holds more episodes than the ones its
//! cached download fetches, and those it skips were never read. They
//! are read now as the file selection reads a torrent for Play
//! ([`AnimeChoice::play`]), on the entry the playing video is of, with
//! no season chain: the tracker's chain is the screens', not playback's.
//!
//! A file is the next episode only when the reading is sure of it:
//!
//! - the playing video reads as its own number the same way, so the
//!   torrent numbers its files as the download recorded them (an
//!   absolute number mapped across a chain at the pick does not);
//! - the file reads as one regular episode, the next number, in the
//!   same season as the playing video's name gives, and its number is
//!   not a guess among several bare numbers ([`Reason::GuessedNumber`]).
//!   With no chain, a name has one reading only: an extra, a range or
//!   another season never reads as the next episode.
//!
//! Anything else falls through to the next step of
//! [`super::Playback::next_after`].

use domain::download::{DownloadPurpose, DownloadState};
use domain::episode::EpisodeNumber;
use domain::ids::DownloadId;
use parser::episode_match::Reason;
use storage::Store;
use torrent::metainfo::Metainfo;

use super::{NextEpisode, NextSource, PlaybackError, StreamedCompanion};
use crate::services::anime::{AnimeHoldings, Episodes};
use crate::services::model::StreamedEpisode;
use crate::services::selection::anime::{AnimeChoice, Context};

/// The episode after `playing`, video `file` of `download`, when the
/// same torrent has it (see the [module](self)); `None` otherwise, for a
/// download that is not a cached one the engine still holds, or one
/// whose torrent is not stored yet.
///
/// # Errors
///
/// [`PlaybackError::Store`].
pub(super) fn next_in(
    store: &Store,
    download: DownloadId,
    file: u32,
    playing: &StreamedEpisode,
) -> Result<Option<NextEpisode>, PlaybackError> {
    let Some(d) = store.download(download)? else {
        return Ok(None);
    };
    // What the download service adds files to: a cached download it
    // still has ([`DownloadService::play_more_of`]).
    if d.purpose != DownloadPurpose::Cache
        || !matches!(
            d.state,
            DownloadState::Downloading
                | DownloadState::Paused
                | DownloadState::Seeding
                | DownloadState::Done
        )
    {
        return Ok(None);
    }
    let Some(bytes) = store.download_torrent(download)? else {
        return Ok(None);
    };
    let metainfo = match Metainfo::from_saved(&bytes) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("cannot read the stored torrent of {download}: {e:?}");
            return Ok(None);
        }
    };
    let Some(entry) = crate::services::convert::to_remote_id(&playing.entry) else {
        return Ok(None);
    };
    let (Some(after), Some(now)) = (
        playing.number.checked_add(1).and_then(EpisodeNumber::whole),
        EpisodeNumber::whole(playing.number),
    ) else {
        return Ok(None);
    };
    let episodes = Episodes::new(entry, None, None, None);
    let have = AnimeHoldings::default();
    let context = Context {
        episodes: &episodes,
        have: &have,
        release: None,
    };
    let choice = AnimeChoice::play(&metainfo, context, Some(after));
    let index = usize::try_from(file).ok();
    let Some(current) = choice.videos().iter().find(|v| Some(v.file) == index) else {
        return Ok(None);
    };
    if current.episode_of(entry) != Some(now) {
        return Ok(None);
    }
    let Some(next) = choice.chosen_video() else {
        return Ok(None);
    };
    let sure = next.episode_of(entry) == Some(after)
        && next.season == current.season
        && !next.episodes.reasons().contains(&Reason::GuessedNumber);
    if !sure {
        return Ok(None);
    }
    let Ok(video) = u32::try_from(next.file) else {
        return Ok(None);
    };
    let records = choice.records();
    let add = choice
        .files()
        .into_iter()
        .filter_map(|i| Some((u32::try_from(i).ok()?, records.get(&i).copied())))
        .collect();
    // A download that records the entry of the playing video records
    // the next one's too, so the entry's page finds it.
    let records_entries = store
        .download_entries(download)?
        .into_iter()
        .any(|(i, _)| i == file);
    let entries = if records_entries {
        vec![(video, playing.entry.clone())]
    } else {
        Vec::new()
    };
    let companions = next
        .companions
        .iter()
        .map(|c| StreamedCompanion {
            file: c.file,
            role: c.role,
            language: c.tag.clone(),
            label: c.label.clone(),
        })
        .collect();
    let work = d.work_title.unwrap_or(d.name);
    let number = playing.number.saturating_add(1);
    Ok(Some(NextEpisode {
        number: domain::library::Number::whole(number),
        title: None,
        source: NextSource::Torrent {
            download,
            file: video,
            companions,
            title: format!("{work} – {number}"),
            add,
            entries,
        },
    }))
}
