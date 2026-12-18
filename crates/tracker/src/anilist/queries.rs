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
            "status progress progressVolumes score(format: POINT_100) updatedAt media { ",
            media_fields!(),
            " }"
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

/// Creates or changes one list entry. Never run against the live API in
/// tests: the schema check validates it by introspection only.
pub const SAVE_ENTRY: &str = concat!(
    "mutation Save($mediaId: Int!, $status: MediaListStatus, $progress: Int, $progressVolumes: Int) { ",
    "SaveMediaListEntry(mediaId: $mediaId, status: $status, progress: $progress, progressVolumes: $progressVolumes) { ",
    entry_fields!(),
    " } }"
);

/// Every operation, with its name, for the schema check.
pub const ALL: [(&str, &str); 5] = [
    ("VIEWER", VIEWER),
    ("LIST", LIST),
    ("MEDIA", MEDIA),
    ("SEARCH", SEARCH),
    ("SAVE_ENTRY", SAVE_ENTRY),
];
