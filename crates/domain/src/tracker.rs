// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Links between local works and entries on a list tracker.

use std::fmt;
use std::str::FromStr;

use crate::ParseError;
use crate::ids::WorkId;
use crate::time::Timestamp;

/// Which tracker a link points to: a short lowercase key chosen by the
/// tracker adapter, such as `example`. The domain names no tracker.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackerKey(String);

impl TrackerKey {
    /// Longest key accepted.
    pub const MAX_LEN: usize = 32;

    /// Validates a key: 1 to [`Self::MAX_LEN`] characters of `a-z`, `0-9`
    /// and `-`.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the key is empty, too long or has other
    /// characters.
    pub fn new(key: &str) -> Result<Self, ParseError> {
        let valid = !key.is_empty()
            && key.len() <= Self::MAX_LEN
            && key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(Self(key.to_owned()))
        } else {
            Err(ParseError::new("tracker key", key))
        }
    }

    /// The key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrackerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The id of an entry on the tracker, as the tracker writes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteId(String);

impl RemoteId {
    /// Wraps a remote id.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the id is empty or longer than 256 bytes.
    pub fn new(id: &str) -> Result<Self, ParseError> {
        if id.is_empty() || id.len() > 256 {
            Err(ParseError::new("remote id", id))
        } else {
            Ok(Self(id.to_owned()))
        }
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemoteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a work sits on the user's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListStatus {
    /// Planned, not started.
    Planning,
    /// Reading or watching now.
    Current,
    /// Finished.
    Completed,
    /// On hold.
    Paused,
    /// Abandoned.
    Dropped,
    /// Reading or watching again.
    Repeating,
}

impl ListStatus {
    /// Stable lowercase name, used when the status is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planning => "planning",
            Self::Current => "current",
            Self::Completed => "completed",
            Self::Paused => "paused",
            Self::Dropped => "dropped",
            Self::Repeating => "repeating",
        }
    }

    /// Every status, in list order.
    pub const ALL: [Self; 6] = [
        Self::Planning,
        Self::Current,
        Self::Completed,
        Self::Paused,
        Self::Dropped,
        Self::Repeating,
    ];
}

impl FromStr for ListStatus {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| ParseError::new("list status", s))
    }
}

/// A score from 0 to 100. Adapters convert from and to the tracker's scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Score(u8);

impl Score {
    /// Validates a score.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the score is above 100.
    pub fn new(points: u8) -> Result<Self, ParseError> {
        if points <= 100 {
            Ok(Self(points))
        } else {
            Err(ParseError::new("score", &points.to_string()))
        }
    }

    /// The score, 0 to 100.
    #[must_use]
    pub const fn points(self) -> u8 {
        self.0
    }
}

/// A local work linked to an entry on a tracker, with the list state last
/// seen there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerLink {
    /// The local work.
    pub work: WorkId,
    /// The tracker.
    pub tracker: TrackerKey,
    /// The entry on the tracker.
    pub remote_id: RemoteId,
    /// The list status on the tracker, if the work is on the list.
    pub status: Option<ListStatus>,
    /// The user's score on the tracker, if any.
    pub score: Option<Score>,
    /// Progress (chapters) on the tracker, if known.
    pub remote_progress: Option<u32>,
    /// When this state was read from or written to the tracker.
    pub synced_at: Option<Timestamp>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_keys_are_validated() {
        assert_eq!(TrackerKey::new("example-2").unwrap().as_str(), "example-2");
        for bad in ["", "Example", "a b", "ex_ample", &"a".repeat(33)] {
            assert!(TrackerKey::new(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn remote_ids_must_be_non_empty_and_bounded() {
        assert!(RemoteId::new("12345").is_ok());
        assert!(RemoteId::new("").is_err());
        assert!(RemoteId::new(&"9".repeat(257)).is_err());
    }

    #[test]
    fn list_status_round_trips() {
        for status in ListStatus::ALL {
            assert_eq!(status.as_str().parse::<ListStatus>().unwrap(), status);
        }
        assert!("reading".parse::<ListStatus>().is_err());
    }

    #[test]
    fn scores_stop_at_100() {
        assert_eq!(Score::new(100).unwrap().points(), 100);
        assert!(Score::new(101).is_err());
    }
}
