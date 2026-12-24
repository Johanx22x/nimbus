// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Playback of episodes (ADR 0024): where a library episode stopped,
//! whether it was watched, the handover of what was watched in the
//! engine when a file is placed, and the tracks chosen for a work.
//!
//! Rules kept here, whatever the caller does:
//!
//! - Every write merges with what is stored
//!   ([`EpisodeProgress::merge`]): the newer position wins, the larger
//!   played time stays, and an episode watched stays watched. Nothing here makes an episode unwatched;
//!   [`Store::set_progress`] does, on purpose.
//! - An episode is a chapter of an anime work: its `completed` is
//!   "watched", so work progress and sync count it as they count
//!   chapters.
//! - The handover moves a placed file's playback to its chapter in the
//!   same transaction as the download's link to its work, and clears it
//!   from the file only once it is on the chapter.

use domain::episode::{PlaybackPosition, Season, Watched};
use domain::ids::{ChapterId, DownloadId, WorkId};
use domain::library::{MediaKind, Number};
use domain::playback::{
    EpisodeProgress, MAX_LANGUAGE_LEN, TrackChoice, TrackPrefs, TrackPrefsOwner,
};
use domain::time::Timestamp;
use rusqlite::{OptionalExtension, Transaction, params};

use crate::codec::{number_from_sql, to_u32};
use crate::error::{Error, Result};
use crate::library::check_label;
use crate::outbox::Enqueued;
use crate::progress::{Queue, enqueue_with};
use crate::store::Store;
use crate::tracker::require_work;

/// A library episode as sync maps it onto a tracker entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeRef {
    /// Its chapter.
    pub chapter: ChapterId,
    /// The anime work it is an episode of.
    pub work: WorkId,
    /// Its episode number, if its name gave one.
    pub number: Option<Number>,
    /// The season its name gave, if any.
    pub season: Option<Season>,
}

impl Store {
    /// The episode `chapter` is; `None` if there is no such chapter or
    /// it is not of an anime work.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn episode(&self, chapter: ChapterId) -> Result<Option<EpisodeRef>> {
        self.read(|tx| {
            let row: Option<(i64, Option<i64>, Option<i64>)> = tx
                .query_row(
                    "SELECT c.work_id, c.number, c.season FROM chapters c
                     JOIN works w ON w.id = c.work_id
                     WHERE c.id = ?1 AND w.kind = 'anime'",
                    [chapter.raw()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            row.map(|(work, number, season)| episode_ref(chapter.raw(), work, number, season))
                .transpose()
        })
    }

    /// The watched episodes of `work`, missing ones included, as
    /// [`Store::highest_completed_since`] counts them: with `since`, only
    /// those last watched at or after it. By chapter id.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn watched_episodes(
        &self,
        work: WorkId,
        since: Option<Timestamp>,
    ) -> Result<Vec<EpisodeRef>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT c.id, c.number, c.season FROM chapters c
                 JOIN chapter_progress p ON p.chapter_id = c.id
                 JOIN works w ON w.id = c.work_id
                 WHERE c.work_id = ?1 AND w.kind = 'anime' AND p.completed = 1
                   AND (?2 IS NULL OR p.completed_at >= ?2)
                 ORDER BY c.id",
            )?;
            let rows = stmt
                .query_map(params![work.raw(), since.map(Timestamp::as_millis)], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<(i64, Option<i64>, Option<i64>)>>>()?;
            rows.into_iter()
                .map(|(id, number, season)| episode_ref(id, work.raw(), number, season))
                .collect()
        })
    }

    /// The seasons the episodes of `work` name, missing ones included,
    /// lowest first, each once: one season means the work is that
    /// season's.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn episode_seasons(&self, work: WorkId) -> Result<Vec<Season>> {
        self.read(|tx| {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT season FROM chapters
                 WHERE work_id = ?1 AND season IS NOT NULL ORDER BY season",
            )?;
            let rows = stmt
                .query_map([work.raw()], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            rows.into_iter()
                .map(|s| to_u32(s, "season").map(Season::new))
                .collect()
        })
    }

    /// Where playback of an episode stopped and whether it was watched;
    /// `None` if it was never played nor marked.
    ///
    /// # Errors
    ///
    /// Database errors, or [`Error::Invalid`] for a stored value out of range.
    pub fn episode_progress(&self, chapter: ChapterId) -> Result<Option<EpisodeProgress>> {
        self.read(|tx| Ok(chapter_playback(tx, chapter)?.map(|stored| stored.progress)))
    }

    /// Records playback of a library episode, merged with what is stored
    /// ([`EpisodeProgress::merge`]), and, in the same transaction, queues
    /// `queue` for its [target](Queue::target), else the chapter's work,
    /// only when something changed. Returns whether it did, and what the
    /// enqueue did.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] if the chapter, or the work the queue names,
    /// does not exist; [`Error::Invalid`] if it is not a chapter of an
    /// anime work.
    pub fn record_playback(
        &self,
        chapter: ChapterId,
        progress: EpisodeProgress,
        queue: Option<Queue>,
    ) -> Result<(bool, Option<Enqueued>)> {
        self.write(move |tx| {
            let (work, kind) = chapter_work(tx, chapter)?;
            if kind != MediaKind::Anime {
                return Err(Error::Invalid(format!(
                    "{chapter} is not an episode: its work is {}",
                    kind.as_str()
                )));
            }
            if !merge_into_chapter(tx, chapter, progress)? {
                return Ok((false, None));
            }
            let Some(queue) = queue else {
                return Ok((true, None));
            };
            let queued = enqueue_with(tx, work, queue, progress.updated_at)?;
            Ok((true, Some(queued)))
        })
    }

    /// The tracks chosen for `owner`, if any were.
    ///
    /// # Errors
    ///
    /// Database errors only.
    pub fn track_prefs(&self, owner: &TrackPrefsOwner) -> Result<Option<TrackPrefs>> {
        let owner = owner.clone();
        self.read(move |tx| {
            let (work, tracker, remote) = owner_columns(&owner);
            tx.query_row(
                "SELECT audio_lang, audio_name, sub_lang, sub_name, subs_on FROM track_prefs
                 WHERE (?1 IS NOT NULL AND work_id = ?1)
                    OR (?1 IS NULL AND tracker = ?2 AND remote_id = ?3)",
                params![work, tracker, remote],
                |r| {
                    Ok(TrackPrefs {
                        audio: TrackChoice {
                            language: r.get(0)?,
                            name: r.get(1)?,
                        },
                        subtitle: TrackChoice {
                            language: r.get(2)?,
                            name: r.get(3)?,
                        },
                        subtitles_on: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Error::from)
        })
    }

    /// Records the tracks chosen for `owner`, in place of earlier ones.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if a language is empty, over
    /// [`MAX_LANGUAGE_LEN`] bytes or holds hidden characters, or a name is
    /// not a label ([`domain::playback::MAX_LABEL_LEN`]);
    /// [`Error::NotFound`] if the owner is a work that does not exist.
    pub fn set_track_prefs(
        &self,
        owner: &TrackPrefsOwner,
        prefs: &TrackPrefs,
        at: Timestamp,
    ) -> Result<()> {
        for choice in [&prefs.audio, &prefs.subtitle] {
            if let Some(language) = &choice.language
                && (language.is_empty()
                    || language.len() > MAX_LANGUAGE_LEN
                    || language.chars().any(domain::text::is_hidden))
            {
                return Err(Error::Invalid(format!(
                    "a track language has 1 to {MAX_LANGUAGE_LEN} bytes and no hidden characters"
                )));
            }
            if let Some(name) = &choice.name {
                check_label("track", name)?;
            }
        }
        let owner = owner.clone();
        let prefs = prefs.clone();
        self.write(move |tx| {
            if let TrackPrefsOwner::Work(work) = owner {
                require_work(tx, work)?;
            }
            let (work, tracker, remote) = owner_columns(&owner);
            tx.execute(
                "DELETE FROM track_prefs
                 WHERE (?1 IS NOT NULL AND work_id = ?1)
                    OR (?1 IS NULL AND tracker = ?2 AND remote_id = ?3)",
                params![work, tracker, remote],
            )?;
            tx.execute(
                "INSERT INTO track_prefs (work_id, tracker, remote_id, audio_lang, audio_name,
                                          sub_lang, sub_name, subs_on, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    work,
                    tracker,
                    remote,
                    prefs.audio.language,
                    prefs.audio.name,
                    prefs.subtitle.language,
                    prefs.subtitle.name,
                    prefs.subtitles_on,
                    at.as_millis()
                ],
            )?;
            Ok(())
        })
    }
}

fn episode_ref(
    chapter: i64,
    work: i64,
    number: Option<i64>,
    season: Option<i64>,
) -> Result<EpisodeRef> {
    Ok(EpisodeRef {
        chapter: ChapterId::from_raw(chapter),
        work: WorkId::from_raw(work),
        number: number_from_sql(number)?,
        season: season
            .map(|s| to_u32(s, "season").map(Season::new))
            .transpose()?,
    })
}

/// The columns naming `owner`: work, tracker, remote id.
fn owner_columns(owner: &TrackPrefsOwner) -> (Option<i64>, Option<&str>, Option<&str>) {
    match owner {
        TrackPrefsOwner::Work(work) => (Some(work.raw()), None, None),
        TrackPrefsOwner::Remote { tracker, remote_id } => {
            (None, Some(tracker.as_str()), Some(remote_id.as_str()))
        }
    }
}

/// The work of a chapter and its kind.
fn chapter_work(tx: &Transaction<'_>, chapter: ChapterId) -> Result<(WorkId, MediaKind)> {
    let row: Option<(i64, String)> = tx
        .query_row(
            "SELECT w.id, w.kind FROM chapters c JOIN works w ON w.id = c.work_id
             WHERE c.id = ?1",
            [chapter.raw()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (work, kind) = row.ok_or(Error::NotFound {
        what: "chapter",
        id: chapter.raw(),
    })?;
    let kind = kind
        .parse()
        .map_err(|e: domain::ParseError| Error::Invalid(e.to_string()))?;
    Ok((WorkId::from_raw(work), kind))
}

/// A `chapter_progress` row as playback sees it.
struct StoredPlayback {
    page: i64,
    progress: EpisodeProgress,
}

fn chapter_playback(tx: &Transaction<'_>, chapter: ChapterId) -> Result<Option<StoredPlayback>> {
    type Row = (
        i64,
        bool,
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    );
    let row: Option<Row> = tx
        .query_row(
            "SELECT page, completed, updated_at, completed_at, position_ms, duration_ms, played_ms
             FROM chapter_progress WHERE chapter_id = ?1",
            [chapter.raw()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((page, completed, updated_at, completed_at, position, duration, played)) = row else {
        return Ok(None);
    };
    Ok(Some(StoredPlayback {
        page,
        progress: EpisodeProgress {
            position: position_from_sql(position, duration)?,
            played_ms: played_from_sql(played)?,
            // A chapter finished before V3 kept no time; its last progress
            // stands in, as the V3 migration did.
            watched: completed.then(|| Watched {
                at: Timestamp::from_millis(completed_at.unwrap_or(updated_at)),
            }),
            updated_at: Timestamp::from_millis(updated_at),
        },
    }))
}

/// Merges `progress` into a chapter's stored progress. Returns whether
/// anything changed.
pub(crate) fn merge_into_chapter(
    tx: &Transaction<'_>,
    chapter: ChapterId,
    progress: EpisodeProgress,
) -> Result<bool> {
    let stored = chapter_playback(tx, chapter)?;
    let merged = match &stored {
        Some(s) => s.progress.merge(progress),
        None => progress.clamped(),
    };
    if stored.as_ref().is_some_and(|s| s.progress == merged) {
        return Ok(false);
    }
    let (position, duration) = position_to_sql(merged.position);
    tx.execute(
        "INSERT INTO chapter_progress (chapter_id, page, completed, updated_at, completed_at,
                                       position_ms, duration_ms, played_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (chapter_id) DO UPDATE SET
             completed = excluded.completed,
             updated_at = excluded.updated_at,
             completed_at = excluded.completed_at,
             position_ms = excluded.position_ms,
             duration_ms = excluded.duration_ms,
             played_ms = excluded.played_ms",
        params![
            chapter.raw(),
            stored.map_or(0, |s| s.page),
            merged.watched.is_some(),
            merged.updated_at.as_millis(),
            merged.watched.map(|w| w.at.as_millis()),
            position,
            duration,
            merged.played_ms
        ],
    )?;
    Ok(true)
}

/// Moves the playback of `download`'s placed files to the chapters a
/// scan made of them in `work`, as the download is linked to it. A file
/// is its chapter when the chapter is in `work`, in the library folder
/// the download placed into, at the file's placed path; a present
/// chapter is preferred to a missing one. A file whose chapter is not
/// found keeps its playback, for a later link. Returns how many files
/// handed theirs over.
pub(crate) fn hand_over_in(
    tx: &Transaction<'_>,
    download: DownloadId,
    work: WorkId,
) -> Result<usize> {
    type Row = (
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
    );
    let rows: Vec<Row> = {
        let mut stmt = tx.prepare(
            "SELECT f.file_index,
                    (SELECT c.id FROM chapters c
                     JOIN works w ON w.id = c.work_id
                     JOIN folders fo ON fo.id = w.folder_id
                     WHERE w.id = ?2 AND fo.path = d.library_root AND c.path = f.placed_path
                     ORDER BY c.missing_since IS NOT NULL, c.id LIMIT 1),
                    f.position_ms, f.duration_ms, f.played_ms, f.watched_at, f.last_played_at
             FROM download_files f JOIN downloads d ON d.id = f.download_id
             WHERE f.download_id = ?1 AND f.status = 'placed'
               AND (f.position_ms IS NOT NULL OR f.watched_at IS NOT NULL)
             ORDER BY f.file_index",
        )?;
        stmt.query_map(params![download.raw(), work.raw()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut moved = 0;
    for (index, chapter, position, duration, played_ms, watched, played) in rows {
        let Some(chapter) = chapter else {
            continue;
        };
        let progress = EpisodeProgress {
            position: position_from_sql(position, duration)?,
            played_ms: played_from_sql(played_ms)?,
            watched: watched.map(|at| Watched {
                at: Timestamp::from_millis(at),
            }),
            updated_at: Timestamp::from_millis(played),
        };
        merge_into_chapter(tx, ChapterId::from_raw(chapter), progress)?;
        tx.execute(
            "UPDATE download_files SET position_ms = NULL, duration_ms = NULL, played_ms = NULL,
                                      watched_at = NULL
             WHERE download_id = ?1 AND file_index = ?2",
            params![download.raw(), index],
        )?;
        moved += 1;
    }
    Ok(moved)
}

/// A stored position and duration, both or neither.
pub(crate) fn position_from_sql(
    position: Option<i64>,
    duration: Option<i64>,
) -> Result<Option<PlaybackPosition>> {
    match (position, duration) {
        (None, None) => Ok(None),
        (Some(position), Some(duration)) => {
            let ms = |v: i64| {
                u64::try_from(v)
                    .map_err(|_| Error::Invalid(format!("stored playback time {v} is negative")))
            };
            let stored = PlaybackPosition::from_millis(ms(position)?, ms(duration)?)
                .map_err(|e| Error::Invalid(format!("stored playback position: {e}")))?;
            if i64::from(stored.position_millis()) != position {
                return Err(Error::Invalid(
                    "a stored position is past its duration".into(),
                ));
            }
            Ok(Some(stored))
        }
        _ => Err(Error::Invalid("a stored position is half recorded".into())),
    }
}

/// A stored played time, in milliseconds.
pub(crate) fn played_from_sql(played: Option<i64>) -> Result<Option<u32>> {
    played
        .map(|ms| {
            u32::try_from(ms)
                .map_err(|_| Error::Invalid(format!("stored played time {ms} is out of range")))
        })
        .transpose()
}

/// The columns of a position: position and duration in milliseconds.
pub(crate) fn position_to_sql(position: Option<PlaybackPosition>) -> (Option<i64>, Option<i64>) {
    match position {
        None => (None, None),
        Some(p) => (
            Some(i64::from(p.position_millis())),
            Some(i64::from(p.duration_millis())),
        ),
    }
}
