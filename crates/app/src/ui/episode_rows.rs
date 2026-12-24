// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An anime's Episodes list from all that is known of each episode
//! (flows G1, G6 and G8): the tracker's rows, or 1 to the entry's count;
//! the files on disk; the episodes in the stream cache; and what plays
//! now. [`episode_rows`] is pure: the page gathers the facts and words.
//!
//! For each row:
//!
//! - **Watched** when the tracker counts it, or its file or its cached
//!   stream was watched here. The next row is the first one out after
//!   the last watched; with none watched, the first partly watched one,
//!   else the one the tracker marks. Only the entry's own rows count
//!   for it, when it has any: not the files after them.
//! - **Play** plays its file on disk, else its cached stream, else, for
//!   a work with an entry on the tracker, picks a release for it
//!   (one-click Play, ADR 0030). A row not out yet has none.
//! - **Find** is on a row out yet with neither a file nor a stream.
//! - **Other releases** is on a row out yet with a file or a stream, for
//!   a work with an entry on the tracker: the release list for that
//!   episode, to play or download another release of it.
//! - **The resume bar** shows how far a partly watched episode got: the
//!   player's position while it plays, else the one saved.
//! - **The note**: "Streaming" while it streams, the saved time on the
//!   next row, "Cached" on a stream kept in the cache; a file in the
//!   library has none.
//!
//! Files on disk whose number no row has (past the count, or with no
//! number) come after the rows, by number, the unnumbered last.

use domain::{
    episode::PlaybackPosition,
    ids::{ChapterId, DownloadId},
};
use gpui::SharedString;

use super::episode_list::{Item, Play, Row, State, Watch};

/// An episode's file in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    /// Its chapter.
    pub chapter: ChapterId,
    /// Its episode number, if its name gave one.
    pub number: Option<u32>,
    /// What its row's first column shows, for a row of its own.
    pub shown: SharedString,
    /// Its title, for a row of its own.
    pub title: SharedString,
    /// Watched here.
    pub watched: bool,
    /// Where playback stopped.
    pub position: Option<PlaybackPosition>,
}

/// An episode in the stream cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InCache {
    /// The cached download.
    pub download: DownloadId,
    /// The video's index in its torrent.
    pub file: u32,
    /// The episode of the page's entry it is.
    pub number: u32,
    /// Watched here.
    pub watched: bool,
    /// Where playback stopped.
    pub position: Option<PlaybackPosition>,
}

/// What plays now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Live {
    /// The file or the cached stream.
    pub play: Play,
    /// How far it got, in thousandths, when the player knows.
    pub at: Option<u16>,
    /// For a stream, how much of it has arrived, in percent.
    pub received: Option<u8>,
}

/// The note a row's last column says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// The next row, partly watched: "Next · 12:40".
    Next {
        /// The saved position, in whole seconds.
        secs: u64,
    },
    /// Kept in the stream cache.
    Cached,
    /// Being streamed: "Streaming · 38%".
    Streaming {
        /// How much has arrived, when known.
        received: Option<u8>,
    },
}

/// What the list is built from.
pub struct Facts<'a> {
    /// The tracker's rows, or 1 to the entry's count; may be empty.
    pub base: Vec<Row>,
    /// The files on disk.
    pub disk: &'a [OnDisk],
    /// The episodes in the stream cache.
    pub cache: &'a [InCache],
    /// What plays now.
    pub live: Option<Live>,
    /// The work has an entry on the tracker: an episode not on disk can
    /// be found and played.
    pub remote: bool,
}

/// `p` in thousandths, if past the start.
fn thousandths(p: PlaybackPosition) -> Option<u16> {
    let t = u64::from(p.position_millis()) * 1000 / u64::from(p.duration_millis());
    (p.position_millis() > 0).then(|| u16::try_from(t.min(1000)).unwrap_or(1000))
}

/// The list's rows, as the [module](self) says, their notes in the words
/// of `say`.
#[must_use]
pub fn episode_rows(facts: Facts<'_>, say: &dyn Fn(Note) -> SharedString) -> Vec<Item> {
    let Facts {
        base,
        disk,
        cache,
        live,
        remote,
    } = facts;
    let listed = base.len();
    let rows = attach(base, disk);
    let base_next = rows.iter().position(|(r, _)| r.state == State::Next);
    let mut out: Vec<Row> = Vec::with_capacity(rows.len());
    for (mut row, on) in rows {
        let cached = on
            .is_none()
            .then(|| {
                let n = row.number?;
                cache.iter().find(|c| c.number == n)
            })
            .flatten();
        let watched = row.state == State::Done
            || on.is_some_and(|d| d.watched)
            || cached.is_some_and(|c| c.watched);
        let play = if row.state == State::NotAired {
            None
        } else if let Some(d) = on {
            Some(Play::Chapter(d.chapter))
        } else if let Some(c) = cached {
            Some(Play::Cached {
                download: c.download,
                file: c.file,
            })
        } else {
            row.number.filter(|_| remote).map(Play::Episode)
        };
        let playing = live.filter(|l| play == Some(l.play));
        let saved = on.map_or_else(|| cached.and_then(|c| c.position), |d| d.position);
        let resume = if watched {
            None
        } else {
            playing
                .and_then(|l| l.at)
                .or_else(|| saved.and_then(thousandths))
        };
        let streaming = playing.is_some_and(|_| cached.is_some());
        let listable = remote && row.state != State::NotAired && row.number.is_some();
        let held = on.is_some() || cached.is_some();
        row.watch = Watch {
            play,
            find: listable && !held,
            releases: listable && held,
            resume,
            at_secs: saved
                .filter(|p| !watched && p.position_millis() > 0)
                .map(|p| p.position().as_secs()),
            live: streaming,
        };
        row.chapter = on.map(|d| d.chapter);
        if watched {
            row.state = State::Done;
        } else if row.state != State::NotAired {
            row.state = State::Open;
        }
        row.note = if streaming {
            Some(say(Note::Streaming {
                received: playing.and_then(|l| l.received),
            }))
        } else if cached.is_some() {
            Some(say(Note::Cached))
        } else {
            None
        };
        out.push(row);
    }
    mark_next(&mut out, listed, base_next);
    // The next row's note carries its saved time.
    for row in &mut out {
        if row.state == State::Next
            && !row.watch.live
            && let Some(secs) = row.watch.at_secs.filter(|_| row.watch.resume.is_some())
        {
            row.note = Some(say(Note::Next { secs }));
        }
    }
    out.into_iter().map(Item::Row).collect()
}

/// Each row of `base` with its file on disk, by number, the first not
/// taken; then the files no row has, by number, the unnumbered last.
fn attach(base: Vec<Row>, disk: &[OnDisk]) -> Vec<(Row, Option<&OnDisk>)> {
    let mut used = vec![false; disk.len()];
    let mut rows: Vec<(Row, Option<&OnDisk>)> = base
        .into_iter()
        .map(|r| {
            let on = r.number.and_then(|n| {
                let i = disk
                    .iter()
                    .enumerate()
                    .position(|(i, d)| !used[i] && d.number == Some(n))?;
                used[i] = true;
                Some(&disk[i])
            });
            (r, on)
        })
        .collect();
    let mut extra: Vec<&OnDisk> = disk
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|(d, _)| d)
        .collect();
    extra.sort_by_key(|d| d.number.map_or((1, 0), |n| (0, n)));
    rows.extend(extra.into_iter().map(|d| {
        let row = Row {
            number: d.number,
            shown: d.shown.clone(),
            title: d.title.clone(),
            date: None,
            state: State::Open,
            note: None,
            chapter: None,
            watch: Watch::default(),
        };
        (row, Some(d))
    }));
    rows
}

/// Marks the next row: the first out after the last watched; with none
/// watched, the first partly watched, else the tracker's, at `base_next`.
/// Of the first `listed` rows, the entry's own, when there are any: a
/// watched file no row has (an episode 0, one past the count) comes
/// after them, and would leave none next.
fn mark_next(rows: &mut [Row], listed: usize, base_next: Option<usize>) {
    let all = rows.len();
    let own = if listed == 0 { all } else { listed.min(all) };
    let rows = &mut rows[..own];
    let next = match rows.iter().rposition(|r| r.state == State::Done) {
        Some(last) => rows
            .iter()
            .skip(last + 1)
            .position(|r| r.state == State::Open)
            .map(|i| i + last + 1),
        None => rows
            .iter()
            .position(|r| r.watch.resume.is_some() && r.state == State::Open)
            .or(base_next),
    };
    if let Some(i) = next
        && rows[i].state == State::Open
    {
        rows[i].state = State::Next;
    }
}

#[cfg(test)]
#[path = "episode_rows_tests.rs"]
mod tests;
