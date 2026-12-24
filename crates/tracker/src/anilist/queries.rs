// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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

/// The fields read for a work's card: [`media_fields`] and what a grid
/// or result list shows. `weightedScore` is the average score: its old
/// name `averageScore` is deprecated in favour of it.
macro_rules! card_fields {
    () => {
        concat!(
            media_fields!(),
            " format status season seasonYear weightedScore genres ",
            "coverImage { extraLarge large medium color } ",
            "nextAiringEpisode { airingAt episode }"
        )
    };
}

/// The fields read for every list entry, with the two cover sizes the
/// app draws (the largest, and the next as a fallback), the cover's
/// colour for its placeholder, and the banner, so
/// a work in the user's list shows its art without a catalogue read.
macro_rules! entry_fields {
    () => {
        concat!(
            "id status progress progressVolumes score(format: POINT_100) ownScore: score updatedAt ",
            "hiddenFromStatusLists customLists repeat priority private notes advancedScores ",
            "startedAt { year month day } completedAt { year month day } media { ",
            media_fields!(),
            " coverImage { extraLarge large color } bannerImage }"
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
/// Who the token belongs to, with the account's own adult content and
/// title language options, so the app can follow them, and its profile
/// picture.
pub const VIEWER: &str = "query Viewer { Viewer { id name options { displayAdultContent titleLanguage } avatar { large medium } } }";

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

/// Everything a work's page shows, with the logged-in user's entry
/// (`null` without a token or when the work is not in the list). The
/// description is asked for without HTML, but still carries some; the
/// adapter turns it into plain text.
pub const MEDIA_DETAILS: &str = concat!(
    "query MediaDetails($id: Int!, $type: MediaType!) { Media(id: $id, type: $type) { ",
    card_fields!(),
    " description(asHtml: false) bannerImage updatedAt isFavourite ",
    "startDate { year month day } endDate { year month day } ",
    "mediaListEntry { ",
    entry_fields!(),
    " } } }"
);

/// One page of works: a text search or a Discover list. Every filter is
/// optional, the type too (a mixed list); a variable left out of the
/// request does not filter. Both date bounds are exclusive, like the
/// airing time bounds (measured), and so are the count bounds.
pub const MEDIA_PAGE: &str = concat!(
    "query MediaPage($page: Int!, $perPage: Int!, $type: MediaType, $search: String, ",
    "$sort: [MediaSort], $format: MediaFormat, $formats: [MediaFormat], ",
    "$status: MediaStatus, $statuses: [MediaStatus], ",
    "$statusNot: MediaStatus, $genres: [String], $genresNot: [String], ",
    "$tags: [String], $tagsNot: [String], $minTagRank: Int, ",
    "$season: MediaSeason, $seasonYear: Int, $startAfter: FuzzyDateInt, ",
    "$startBefore: FuzzyDateInt, $country: CountryCode, $sources: [MediaSource], ",
    "$episodesAbove: Int, $episodesBelow: Int, $durationAbove: Int, $durationBelow: Int, ",
    "$chaptersAbove: Int, $chaptersBelow: Int, $volumesAbove: Int, $volumesBelow: Int, ",
    "$onList: Boolean, $ids: [Int], $isAdult: Boolean) { ",
    "Page(page: $page, perPage: $perPage) { pageInfo { hasNextPage } ",
    "media(type: $type, search: $search, sort: $sort, format: $format, format_in: $formats, ",
    "status: $status, status_in: $statuses, status_not: $statusNot, ",
    "genre_in: $genres, genre_not_in: $genresNot, tag_in: $tags, tag_not_in: $tagsNot, ",
    "minimumTagRank: $minTagRank, season: $season, seasonYear: $seasonYear, ",
    "startDate_greater: $startAfter, startDate_lesser: $startBefore, ",
    "countryOfOrigin: $country, source_in: $sources, ",
    "episodes_greater: $episodesAbove, episodes_lesser: $episodesBelow, ",
    "duration_greater: $durationAbove, duration_lesser: $durationBelow, ",
    "chapters_greater: $chaptersAbove, chapters_lesser: $chaptersBelow, ",
    "volumes_greater: $volumesAbove, volumes_lesser: $volumesBelow, ",
    "onList: $onList, id_in: $ids, isAdult: $isAdult) { ",
    card_fields!(),
    " } } }"
);

/// One page of a studio's works, by id only: what a Discover list is
/// then narrowed to with `id_in`. The tracker caps these pages at 25
/// (measured).
pub const STUDIO_MEDIA: &str = concat!(
    "query StudioMedia($id: Int!, $page: Int!, $perPage: Int!, $sort: [MediaSort]) { ",
    "Studio(id: $id) { media(page: $page, perPage: $perPage, sort: $sort) { ",
    "pageInfo { hasNextPage } nodes { id } } } }"
);

/// One page of the episodes airing strictly between `$after` and
/// `$before`, optionally only for some works.
pub const AIRING: &str = concat!(
    "query Airing($page: Int!, $perPage: Int!, $after: Int!, $before: Int!, ",
    "$mediaIds: [Int], $sort: [AiringSort]) { ",
    "Page(page: $page, perPage: $perPage) { pageInfo { hasNextPage } ",
    "airingSchedules(airingAt_greater: $after, airingAt_lesser: $before, ",
    "mediaId_in: $mediaIds, sort: $sort) { ",
    "id airingAt episode mediaId media { ",
    card_fields!(),
    " bannerImage } } } }"
);

/// Every genre name the tracker filters by.
pub const GENRES: &str = "query Genres { GenreCollection }";

/// Every tag the tracker filters by, with its group and adult flag.
pub const TAGS: &str = "query Tags { MediaTagCollection { name category isAdult } }";

// The mutations below are never run against the live API in tests: the
// schema check validates them by introspection only.

/// Creates or changes one list entry. Variables that are left out are not
/// changed. `$score` is in the account's own format, `$scoreRaw` the
/// 100-point copy (sent only when the format changed since the edit); a
/// date is cleared by a `FuzzyDateInput` whose parts are all null.
pub const SAVE_ENTRY: &str = concat!(
    "mutation Save($id: Int, $mediaId: Int!, $status: MediaListStatus, $progress: Int, ",
    "$progressVolumes: Int, $customLists: [String], $score: Float, $scoreRaw: Int, ",
    "$repeat: Int, $notes: String, $private: Boolean, $hiddenFromStatusLists: Boolean, ",
    "$startedAt: FuzzyDateInput, $completedAt: FuzzyDateInput) { ",
    "SaveMediaListEntry(id: $id, mediaId: $mediaId, status: $status, progress: $progress, ",
    "progressVolumes: $progressVolumes, customLists: $customLists, score: $score, ",
    "scoreRaw: $scoreRaw, repeat: $repeat, notes: $notes, private: $private, ",
    "hiddenFromStatusLists: $hiddenFromStatusLists, startedAt: $startedAt, ",
    "completedAt: $completedAt) { ",
    entry_fields!(),
    " } }"
);

/// Whether the logged-in user has a work among their favourites.
pub const FAVOURITE: &str = "query Favourite($id: Int!, $type: MediaType!) { \
    Media(id: $id, type: $type) { id isFavourite isFavouriteBlocked } }";

/// Flips one work's favourite. A toggle, never idempotent: always read
/// [`FAVOURITE`] first and after.
pub const TOGGLE_FAVOURITE: &str = "mutation ToggleFavourite($animeId: Int, $mangaId: Int) { \
    ToggleFavourite(animeId: $animeId, mangaId: $mangaId) { \
    anime(page: 1, perPage: 1) { pageInfo { total } } } }";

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
pub const ALL: [(&str, &str); 18] = [
    ("VIEWER", VIEWER),
    ("LIST", LIST),
    ("MEDIA", MEDIA),
    ("SEARCH", SEARCH),
    ("ENTRY", ENTRY),
    ("LIST_OPTIONS", LIST_OPTIONS),
    ("MEDIA_DETAILS", MEDIA_DETAILS),
    ("MEDIA_PAGE", MEDIA_PAGE),
    ("STUDIO_MEDIA", STUDIO_MEDIA),
    ("AIRING", AIRING),
    ("GENRES", GENRES),
    ("TAGS", TAGS),
    ("SAVE_ENTRY", SAVE_ENTRY),
    ("SET_LIST_OPTIONS", SET_LIST_OPTIONS),
    ("DELETE_CUSTOM_LIST", DELETE_CUSTOM_LIST),
    ("DELETE_ENTRY", DELETE_ENTRY),
    ("FAVOURITE", FAVOURITE),
    ("TOGGLE_FAVOURITE", TOGGLE_FAVOURITE),
];
