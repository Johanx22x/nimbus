// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Newtype ids for stored records.
//!
//! Each id wraps the row id that storage assigns, so two kinds of record
//! cannot be mixed up. An id only means something to the store that made it.

use std::fmt;

macro_rules! id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(i64);

        impl $name {
            /// Wraps a raw row id. Only storage should need this.
            #[must_use]
            pub const fn from_raw(raw: i64) -> Self {
                Self(raw)
            }

            /// The raw row id.
            #[must_use]
            pub const fn raw(self) -> i64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}#{}", stringify!($name), self.0)
            }
        }
    };
}

id!(
    /// A library folder the user added.
    FolderId
);
id!(
    /// A work: one manga series, or later one anime.
    WorkId
);
id!(
    /// A volume of a work.
    VolumeId
);
id!(
    /// A chapter: one readable file.
    ChapterId
);
id!(
    /// An entry in the sync outbox.
    OutboxId
);
id!(
    /// A torrent download.
    DownloadId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_round_trips_and_display_names_the_kind() {
        let id = WorkId::from_raw(42);
        assert_eq!(id.raw(), 42);
        assert_eq!(id.to_string(), "WorkId#42");
        assert_eq!(ChapterId::from_raw(7).to_string(), "ChapterId#7");
    }
}
