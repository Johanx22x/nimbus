// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is kept of watching an episode: where playback got to, whether
//! it was watched (ADR 0024), and the audio and subtitle tracks the user
//! chose for a work.

use crate::episode::{PlaybackPosition, Watched};
use crate::ids::WorkId;
use crate::time::Timestamp;
use crate::tracker::{RemoteId, TrackerKey};

/// Longest language tag kept for a track choice, in bytes.
pub const MAX_LANGUAGE_LEN: usize = 16;

/// Longest track or companion label kept, in characters.
pub const MAX_LABEL_LEN: usize = 128;

/// Playback of one episode file: where it got to and whether it was
/// watched.
///
/// The same value is kept for a library chapter and, while the file is
/// still in the engine (a download or a cached stream), for the
/// download's file; it moves from one to the other when the file is
/// placed, merged with [`EpisodeProgress::merge`] so nothing is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeProgress {
    /// Where playback stopped, with the duration mpv reported; `None` if
    /// only the watched state is known.
    pub position: Option<PlaybackPosition>,
    /// Real played time in milliseconds, as the player's watch clock
    /// counted it: the credit a later session starts from. Never more
    /// than the position's duration, and only with a position
    /// ([`Self::clamped`]). A saved position is never credit: resuming
    /// at 20 minutes counts none of them as played.
    pub played_ms: Option<u32>,
    /// When it was last watched to the threshold, if ever.
    pub watched: Option<Watched>,
    /// When this was recorded.
    pub updated_at: Timestamp,
}

impl EpisodeProgress {
    /// The same record with its played time held to what it can be: at
    /// most the position's duration, and none without a position, since
    /// there is nothing to bound it by.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            played_ms: self
                .position
                .and_then(|p| self.played_ms.map(|ms| ms.min(p.duration_millis()))),
            ..self
        }
    }

    /// Both records as one, never losing what either knows:
    ///
    /// - the position is the newer record's (by [`Self::updated_at`]),
    ///   or the other's when the newer has none; on a tie, `other`'s;
    /// - the played time is the larger of the two, [clamped](Self::clamped)
    ///   to the merged position: credit is never lost to an older or a
    ///   shorter record;
    /// - an episode watched in either stays watched, at the later time,
    ///   so watching it again counts as a new watch;
    /// - the time is the later one.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let (older, newer) = if other.updated_at >= self.updated_at {
            (self, other)
        } else {
            (other, self)
        };
        let watched = match (self.watched, other.watched) {
            (Some(a), Some(b)) => Some(if b.at >= a.at { b } else { a }),
            (a, b) => a.or(b),
        };
        Self {
            position: newer.position.or(older.position),
            // Each side as it can be kept first: a record without a
            // position has no credit to give.
            played_ms: self.clamped().played_ms.max(other.clamped().played_ms),
            watched,
            updated_at: newer.updated_at,
        }
        .clamped()
    }
}

/// One track choice: the language and, when the user picked a named
/// track, its title, as mpv reported them and cleaned for display.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct TrackChoice {
    /// The track's language tag, 1 to [`MAX_LANGUAGE_LEN`] bytes.
    pub language: Option<String>,
    /// The track's title, 1 to [`MAX_LABEL_LEN`] characters.
    pub name: Option<String>,
}

impl TrackChoice {
    /// Whether it names nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.language.is_none() && self.name.is_none()
    }
}

/// The tracks the user chose for a work, applied to its next episodes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackPrefs {
    /// The audio track.
    pub audio: TrackChoice,
    /// The subtitle track.
    pub subtitle: TrackChoice,
    /// Whether subtitles are shown.
    pub subtitles_on: bool,
}

/// Whose track choices these are: a local work, or a tracker entry that
/// has no local work yet (an episode streamed from a feed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TrackPrefsOwner {
    /// A work in the library.
    Work(WorkId),
    /// An anime entry on a tracker.
    Remote {
        /// The tracker.
        tracker: TrackerKey,
        /// The entry on it.
        remote_id: RemoteId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(position: Option<u32>, watched: Option<i64>, at: i64) -> EpisodeProgress {
        EpisodeProgress {
            position: position.map(|p| PlaybackPosition::from_millis(p.into(), 1_000_000).unwrap()),
            played_ms: None,
            watched: watched.map(|w| Watched {
                at: Timestamp::from_millis(w),
            }),
            updated_at: Timestamp::from_millis(at),
        }
    }

    #[test]
    fn the_newer_position_wins_and_a_watch_is_never_lost() {
        let old = progress(Some(900_000), Some(10), 10);
        let new = progress(Some(5_000), None, 20);
        let merged = old.merge(new);
        assert_eq!(merged.position, new.position);
        assert_eq!(merged.watched, old.watched);
        assert_eq!(merged.updated_at, Timestamp::from_millis(20));
        assert_eq!(
            new.merge(old),
            merged,
            "the order of the two does not matter"
        );
    }

    #[test]
    fn a_record_without_a_position_keeps_the_other_ones() {
        let old = progress(Some(7_000), None, 10);
        let new = progress(None, Some(30), 30);
        let merged = old.merge(new);
        assert_eq!(merged.position, old.position);
        assert_eq!(merged.watched, new.watched);
    }

    #[test]
    fn the_later_watch_counts_and_a_tie_takes_the_other_position() {
        let a = progress(Some(1), Some(50), 60);
        let b = progress(Some(2), Some(40), 60);
        assert_eq!(a.merge(b).watched, a.watched);
        assert_eq!(a.merge(b).position, b.position);
        assert_eq!(b.merge(a).position, a.position);
    }

    fn with_played(mut p: EpisodeProgress, played: Option<u32>) -> EpisodeProgress {
        p.played_ms = played;
        p
    }

    #[test]
    fn the_larger_played_time_is_kept_whichever_record_is_newer() {
        let old = with_played(progress(Some(900_000), None, 10), Some(800_000));
        let new = with_played(progress(Some(5_000), None, 20), Some(4_000));
        assert_eq!(old.merge(new).played_ms, Some(800_000));
        assert_eq!(new.merge(old).played_ms, Some(800_000));
        let none = progress(Some(5_000), None, 30);
        assert_eq!(none.merge(old).played_ms, Some(800_000));
        assert_eq!(old.merge(none).played_ms, Some(800_000));
    }

    #[test]
    fn played_time_is_held_to_the_duration_and_needs_a_position() {
        let long = with_played(progress(Some(1), None, 10), Some(2_000_000));
        assert_eq!(long.clamped().played_ms, Some(1_000_000));
        let exact = with_played(progress(Some(1), None, 10), Some(1_000_000));
        assert_eq!(exact.clamped(), exact);
        let short = with_played(progress(Some(1), None, 10), Some(999_999));
        assert_eq!(short.clamped(), short);
        let bare = with_played(progress(None, Some(5), 10), Some(7));
        assert_eq!(bare.clamped().played_ms, None);
        assert_eq!(
            bare.merge(progress(None, None, 5)).played_ms,
            None,
            "nothing bounds played time without a position"
        );
        assert_eq!(
            bare.merge(progress(Some(3), None, 5)).played_ms,
            None,
            "nor does the other record's position lend it one"
        );
        assert_eq!(
            long.merge(progress(None, None, 5)).played_ms,
            Some(1_000_000),
            "the merge is clamped too"
        );
    }

    #[test]
    fn an_empty_choice_names_nothing() {
        assert!(TrackChoice::default().is_empty());
        assert!(
            !TrackChoice {
                language: Some("jpn".into()),
                name: None
            }
            .is_empty()
        );
    }
}
