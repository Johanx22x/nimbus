// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Mappings between the domain's types, the tracker crate's own and the
//! UI's. Each crate keeps its own enums on purpose; only this module
//! knows how they line up.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::{library, time::Timestamp, tracker as dom};

use crate::nav;

/// The tracker's kind for a local work's kind.
#[must_use]
pub fn to_remote_kind(kind: library::MediaKind) -> tracker::MediaKind {
    match kind {
        library::MediaKind::Anime => tracker::MediaKind::Anime,
        library::MediaKind::Manga => tracker::MediaKind::Manga,
    }
}

/// The local kind for the tracker's.
#[must_use]
pub fn to_local_kind(kind: tracker::MediaKind) -> library::MediaKind {
    match kind {
        tracker::MediaKind::Anime => library::MediaKind::Anime,
        tracker::MediaKind::Manga => library::MediaKind::Manga,
    }
}

/// The media tab a local work shows under.
#[must_use]
pub fn local_tab(kind: library::MediaKind) -> nav::MediaKind {
    match kind {
        library::MediaKind::Anime => nav::MediaKind::Anime,
        library::MediaKind::Manga => nav::MediaKind::Manga,
    }
}

/// The media tab a tracker entry shows under.
#[must_use]
pub fn remote_tab(kind: tracker::MediaKind) -> nav::MediaKind {
    match kind {
        tracker::MediaKind::Anime => nav::MediaKind::Anime,
        tracker::MediaKind::Manga => nav::MediaKind::Manga,
    }
}

/// The tracker's kind for a media tab.
#[must_use]
pub fn tab_kind(tab: nav::MediaKind) -> tracker::MediaKind {
    match tab {
        nav::MediaKind::Anime => tracker::MediaKind::Anime,
        nav::MediaKind::Manga => tracker::MediaKind::Manga,
    }
}

/// The domain's status for the tracker's.
#[must_use]
pub fn to_domain_status(status: tracker::ListStatus) -> dom::ListStatus {
    use tracker::ListStatus as T;
    match status {
        T::Current => dom::ListStatus::Current,
        T::Planning => dom::ListStatus::Planning,
        T::Completed => dom::ListStatus::Completed,
        T::Dropped => dom::ListStatus::Dropped,
        T::Paused => dom::ListStatus::Paused,
        T::Repeating => dom::ListStatus::Repeating,
    }
}

/// The tracker's status for the domain's.
#[must_use]
pub fn to_remote_status(status: dom::ListStatus) -> tracker::ListStatus {
    use tracker::ListStatus as T;
    match status {
        dom::ListStatus::Current => T::Current,
        dom::ListStatus::Planning => T::Planning,
        dom::ListStatus::Completed => T::Completed,
        dom::ListStatus::Dropped => T::Dropped,
        dom::ListStatus::Paused => T::Paused,
        dom::ListStatus::Repeating => T::Repeating,
    }
}

/// The domain's score for the tracker's (both 0 to 100; the tracker's
/// starts at 1).
#[must_use]
pub fn to_domain_score(score: tracker::Score) -> Option<dom::Score> {
    dom::Score::new(score.points()).ok()
}

/// The domain's remote id for the tracker's numeric one.
///
/// # Panics
///
/// Never: a `u64` in decimal is a valid remote id.
#[must_use]
pub fn to_domain_remote(id: tracker::RemoteId) -> dom::RemoteId {
    // A u64 printed in decimal is never empty and never longer than 20.
    dom::RemoteId::new(&id.0.to_string()).expect("a decimal u64 is a valid remote id")
}

/// The tracker's numeric id for a stored remote id, if it is one.
#[must_use]
pub fn to_remote_id(id: &dom::RemoteId) -> Option<tracker::RemoteId> {
    id.as_str().parse().ok().map(tracker::RemoteId)
}

/// A timestamp as a system time. One the system cannot hold (Windows
/// keeps 1601 to about 30828; Unix holds every timestamp) is the nearest
/// of 1601-01-01 and 9999-12-31, which every system can, instead of a
/// panic: stored and received timestamps are not trusted to be sane.
#[must_use]
pub fn to_system_time(t: Timestamp) -> SystemTime {
    /// 1601-01-01 and 9999-12-31 23:59:59, in seconds from 1970.
    const EARLIEST: u64 = 11_644_473_600;
    const LATEST: u64 = 253_402_300_799;
    let millis = t.as_millis();
    let span = Duration::from_millis(millis.unsigned_abs());
    if millis >= 0 {
        UNIX_EPOCH
            .checked_add(span)
            .unwrap_or_else(|| UNIX_EPOCH + Duration::from_secs(LATEST))
    } else {
        UNIX_EPOCH
            .checked_sub(span)
            .unwrap_or_else(|| UNIX_EPOCH - Duration::from_secs(EARLIEST))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_round_trip_and_ids_parse_back() {
        for status in dom::ListStatus::ALL {
            assert_eq!(to_domain_status(to_remote_status(status)), status);
        }
        let id = tracker::RemoteId(4_242);
        assert_eq!(to_remote_id(&to_domain_remote(id)), Some(id));
        assert_eq!(to_remote_id(&dom::RemoteId::new("abc").unwrap()), None);
        let t = Timestamp::from_millis(-1_500);
        assert_eq!(Timestamp::from_system_time(to_system_time(t)), t);
    }

    #[test]
    fn timestamps_past_what_the_system_holds_keep_their_order() {
        let far = to_system_time(Timestamp::from_millis(i64::MAX / 2));
        let past = to_system_time(Timestamp::from_millis(i64::MIN / 2));
        let now = SystemTime::now();
        assert!(past < UNIX_EPOCH && UNIX_EPOCH < now && now < far);
    }
}
