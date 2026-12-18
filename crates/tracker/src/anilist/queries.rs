// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The adapter's GraphQL operations, written by hand (ADR 0006).
//!
//! Every change here must keep `.github/workflows/tracker-schema.yml`
//! green: it validates each operation against the live schema.

/// The fields read for every work.
macro_rules! media_fields {
    () => {
        "id type isAdult title { romaji english native } synonyms episodes chapters volumes startDate { year }"
    };
}

/// The fields read for every list entry.
macro_rules! entry_fields {
    () => {
        concat!(
            "id status progress progressVolumes score(format: POINT_100) updatedAt ",
            "hiddenFromStatusLists customLists repeat priority private notes advancedScores ",
            "startedAt { year month day } completedAt { year month day } media { ",
            media_fields!(),
            " }"
        )
    };
}

/// Every list option that can be both read and written, per kind. Must
/// match [`super::lists::ROUND_TRIP_FIELDS`]; the schema check compares
/// both with the live schema.
macro_rules! type_option_fields {
    () => {
        "sectionOrder splitCompletedSectionByFormat customLists advancedScoring advancedScoringEnabled"
    };
}

/// The per-kind selection, for the test that it matches the round trip.
#[cfg(test)]
pub const TYPE_OPTION_FIELDS: &str = type_option_fields!();

/// The whole list options selection: the per-kind options plus the
/// settings that only `UpdateUser`'s top-level arguments write, which are
/// read to check that nothing else changed.
macro_rules! list_option_fields {
    () => {
        concat!(
            "mediaListOptions { scoreFormat rowOrder animeList { ",
            type_option_fields!(),
            " } mangaList { ",
            type_option_fields!(),
            " } }"
        )
    };
}
/// Who the token belongs to.
pub const VIEWER: &str = "query Viewer { Viewer { id name } }";

/// A user's whole list of one type, grouped by status (and custom lists).
pub const LIST: &str = concat!(
    "query List($userId: Int!, $type: MediaType!) { ",
    "MediaListCollection(userId: $userId, type: $type) { ",
    "lists { isCustomList entries { ",
    entry_fields!(),
    " } } } }"
);

/// One work by id.
pub const MEDIA: &str = concat!(
    "query Media($id: Int!, $type: MediaType!) { Media(id: $id, type: $type) { ",
    media_fields!(),
    " } }"
);

/// Works by title, best match first.
pub const SEARCH: &str = concat!(
    "query Search($search: String!, $type: MediaType!, $perPage: Int!) { ",
    "Page(page: 1, perPage: $perPage) { ",
    "media(search: $search, type: $type, sort: SEARCH_MATCH) { ",
    media_fields!(),
    " } } }"
);

/// The logged-in user's entry for one work, `null` when the work is not
/// in the list. Through `Media.mediaListEntry` rather than `MediaList`:
/// a missing entry is then `null`, not an error status (measured: a
/// `MediaList` lookup for an unknown user answers HTTP 500).
pub const ENTRY: &str = concat!(
    "query Entry($mediaId: Int!, $type: MediaType!) { ",
    "Media(id: $mediaId, type: $type) { mediaListEntry { ",
    entry_fields!(),
    " } } }"
);

/// The user's whole list options, both kinds.
pub const LIST_OPTIONS: &str = concat!(
    "query ListOptions { Viewer { ",
    list_option_fields!(),
    " } }"
);

// The mutations below are never run against the live API in tests: the
// schema check validates them by introspection only.

/// Creates or changes one list entry. Variables that are left out are not
/// changed.
pub const SAVE_ENTRY: &str = concat!(
    "mutation Save($id: Int, $mediaId: Int!, $status: MediaListStatus, $progress: Int, ",
    "$progressVolumes: Int, $customLists: [String]) { ",
    "SaveMediaListEntry(id: $id, mediaId: $mediaId, status: $status, progress: $progress, ",
    "progressVolumes: $progressVolumes, customLists: $customLists) { ",
    entry_fields!(),
    " } }"
);

/// Writes the list options of both kinds, each sent whole as just read,
/// with only the intended `customLists` changed. Always preceded and
/// followed by a read of [`LIST_OPTIONS`].
pub const SET_LIST_OPTIONS: &str = concat!(
    "mutation SetListOptions($anime: MediaListOptionsInput, $manga: MediaListOptionsInput) { ",
    "UpdateUser(animeListOptions: $anime, mangaListOptions: $manga) { ",
    list_option_fields!(),
    " } }"
);

/// Deletes one custom list; its entries stay in the user's list.
pub const DELETE_CUSTOM_LIST: &str = "mutation DeleteList($name: String!, $type: MediaType!) { \
    DeleteCustomList(customList: $name, type: $type) { deleted } }";

/// Removes one entry from the user's list, by the entry's own id.
pub const DELETE_ENTRY: &str =
    "mutation DeleteEntry($id: Int!) { DeleteMediaListEntry(id: $id) { deleted } }";

/// Every operation, with its name, for the schema check.
pub const ALL: [(&str, &str); 10] = [
    ("VIEWER", VIEWER),
    ("LIST", LIST),
    ("MEDIA", MEDIA),
    ("SEARCH", SEARCH),
    ("ENTRY", ENTRY),
    ("LIST_OPTIONS", LIST_OPTIONS),
    ("SAVE_ENTRY", SAVE_ENTRY),
    ("SET_LIST_OPTIONS", SET_LIST_OPTIONS),
    ("DELETE_CUSTOM_LIST", DELETE_CUSTOM_LIST),
    ("DELETE_ENTRY", DELETE_ENTRY),
];
