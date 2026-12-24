// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only views of the tracker's catalogue: a work's page, search,
//! Discover lists and the airing schedule. Every adapter maps its API to
//! these types.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    ListEntry, ListStatus, Media, MediaKind, PartialDate, RemoteId,
    image::{CoverImages, ImageUrl},
};

/// How a work was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum MediaFormat {
    /// Television series.
    Tv,
    /// Television series with short episodes.
    TvShort,
    /// Film.
    Movie,
    /// Special episode.
    Special,
    /// Released straight to video.
    Ova,
    /// Released online.
    Ona,
    /// Music video.
    Music,
    /// Comic.
    Manga,
    /// Light novel.
    Novel,
    /// Single-chapter comic.
    OneShot,
}

impl MediaFormat {
    /// Which list the format belongs to.
    #[must_use]
    pub fn kind(self) -> MediaKind {
        match self {
            Self::Tv
            | Self::TvShort
            | Self::Movie
            | Self::Special
            | Self::Ova
            | Self::Ona
            | Self::Music => MediaKind::Anime,
            Self::Manga | Self::Novel | Self::OneShot => MediaKind::Manga,
        }
    }
}

/// Where a work is in its release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ReleaseStatus {
    /// Complete.
    Finished,
    /// Still coming out.
    Releasing,
    /// Announced, not out yet.
    NotYetReleased,
    /// Stopped for good before it finished.
    Cancelled,
    /// Paused, expected to resume.
    Hiatus,
}

/// A quarter of the anime year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Season {
    /// January to March.
    Winter,
    /// April to June.
    Spring,
    /// July to September.
    Summer,
    /// October to December.
    Fall,
}

/// A season of a given year: a calendar quarter, counted in its own year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct SeasonYear {
    /// The season.
    pub season: Season,
    /// The year the season is counted in.
    pub year: u16,
}

impl SeasonYear {
    /// The season that `month` (1 to 12) of `year` falls in, by calendar
    /// quarter: January to March is Winter of `year`, October to December
    /// Fall of `year`. `None` for a month outside 1..=12.
    #[must_use]
    pub fn of_month(year: u16, month: u8) -> Option<Self> {
        let season = match month {
            1..=3 => Season::Winter,
            4..=6 => Season::Spring,
            7..=9 => Season::Summer,
            10..=12 => Season::Fall,
            _ => return None,
        };
        Some(Self { season, year })
    }

    /// The season `t` falls in, by the UTC calendar.
    #[must_use]
    pub fn at(t: SystemTime) -> Option<Self> {
        let secs = t.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let (year, month) = civil_year_month(secs / 86_400);
        Self::of_month(u16::try_from(year).ok()?, month)
    }
}

/// Year and month of a day count since 1970-01-01 (proleptic Gregorian).
fn civil_year_month(days: u64) -> (u64, u8) {
    // Shifted so the year starts on 1 March: the leap day is last.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    #[expect(clippy::cast_possible_truncation, reason = "month is 1 to 12")]
    (year, month as u8)
}

/// The next episode to air.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NextAiring {
    /// Its number.
    pub episode: u32,
    /// When it airs, in seconds since the Unix epoch (UTC).
    pub airing_at: u64,
}

/// What a card in a grid or a result list shows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaCard {
    /// Id, kind, titles, counts, start year and the adult flag.
    pub media: Media,
    /// How it was released, if known.
    pub format: Option<MediaFormat>,
    /// Where it is in its release, if known.
    pub status: Option<ReleaseStatus>,
    /// The season it started in (anime), if known.
    pub season: Option<Season>,
    /// The year of that season, if known.
    pub season_year: Option<u16>,
    /// Genre names, as the tracker writes them.
    pub genres: Vec<String>,
    /// Average score of the tracker's users, 0 to 100.
    pub average_score: Option<u8>,
    /// Cover images.
    pub cover: CoverImages,
    /// The next episode, while the work is airing.
    pub next_airing: Option<NextAiring>,
}

/// Everything a work's page shows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MediaDetails {
    /// What its card shows.
    pub card: MediaCard,
    /// The synopsis as plain text; the tracker's markup is removed.
    pub synopsis: Option<String>,
    /// A wide banner image, if the tracker has one.
    pub banner: Option<ImageUrl>,
    /// When it started.
    pub started: Option<PartialDate>,
    /// When it ended.
    pub ended: Option<PartialDate>,
    /// The logged-in user's entry for it; `None` without a token or when
    /// it is not in their list. Never serialised: it is the user's list
    /// data, not the catalogue's, so a copy of the page kept on disk
    /// leaves it out.
    #[serde(skip)]
    pub list_entry: Option<ListEntry>,
    /// Whether the logged-in user has the work among their favourites;
    /// `None` without a token. Never serialised, like
    /// [`MediaDetails::list_entry`].
    #[serde(skip)]
    pub favourite: Option<bool>,
    /// When the tracker last changed the work, in seconds since the Unix
    /// epoch, if it says: what [`crate::Tracker::media_versions`] is
    /// compared with.
    #[serde(default)]
    pub updated_at: Option<u64>,
}

/// Whether results may include works the tracker marks as adult.
///
/// The default excludes them, and with them every work whose flag is
/// unknown. Whether and how the app lets the user change
/// this is an open decision (`docs/spikes/s4.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AdultContent {
    /// Leave adult works out.
    #[default]
    Exclude,
    /// Include them; each result still says whether it is adult.
    Include,
}

/// Which page of results to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub struct PageRequest {
    /// 1 for the first page.
    pub page: u32,
    /// Results per page, from 1 to the adapter's maximum.
    pub per_page: u8,
}

impl PageRequest {
    /// The first page of `per_page` results.
    #[must_use]
    pub fn first(per_page: u8) -> Self {
        Self { page: 1, per_page }
    }

    /// The page after this one.
    #[must_use]
    pub fn next(self) -> Self {
        Self {
            page: self.page.saturating_add(1),
            ..self
        }
    }
}

/// One page of results.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResultPage<T> {
    /// The results, in the order asked for. May be shorter than the page
    /// size, e.g. when adult works or malformed items were left out after
    /// the fact, and longer when an airing schedule was read in chunks
    /// (see [`AiringScope::Media`]).
    pub items: Vec<T>,
    /// The page number these are.
    pub page: u32,
    /// Whether a next page exists.
    pub has_next: bool,
    /// Items of this page that could not be read and were left out.
    pub skipped: usize,
}

impl<T> ResultPage<T> {
    /// No results and no next page.
    #[must_use]
    pub fn empty(page: u32) -> Self {
        Self {
            items: Vec::new(),
            page,
            has_next: false,
            skipped: 0,
        }
    }
}

/// A text search, for the command palette and Discover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// Anime or manga.
    pub kind: MediaKind,
    /// What to look for, in any title.
    pub text: String,
    /// Adult works in or out.
    pub adult: AdultContent,
    /// Which page.
    pub page: PageRequest,
}

/// The ready-made lists on Discover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub enum DiscoverList {
    /// Most active now.
    Trending,
    /// Most popular in a season (anime). Use [`SeasonYear::at`] for the
    /// current one.
    PopularInSeason(SeasonYear),
    /// Announced, not out yet, most awaited first.
    Upcoming,
    /// Best scored of all time.
    AllTimeTop,
    /// Every work the filters let through, in [`DiscoverFilters::sort`]
    /// order: trending first when it is unset.
    Browse,
}

/// The order of a Discover list, set apart from the list itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize)]
pub enum DiscoverSort {
    /// Most active now.
    #[default]
    Trending,
    /// Most users have it in their lists.
    Popularity,
    /// Best scored.
    Score,
    /// Started most recently.
    Newest,
    /// By title, A to Z, in the titles of this language.
    Title(TitleOrder),
    /// Best match for [`DiscoverFilters::search`] first; needs a search.
    Relevance,
}

/// Which of a work's titles an A to Z order follows. The tracker sorts
/// by one of them; pick the one the cards show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize)]
pub enum TitleOrder {
    /// The romanised title.
    #[default]
    Romaji,
    /// The English title.
    English,
    /// The title in its own script.
    Native,
}

/// Narrows a Discover list. Fields left `None` or empty do not filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize)]
pub struct DiscoverFilters {
    /// The order; `None` keeps the list's own.
    pub sort: Option<DiscoverSort>,
    /// Only works whose titles match this text, trimmed and not empty.
    pub search: Option<String>,
    /// Only this format; it must belong to the query's kind.
    pub format: Option<MediaFormat>,
    /// Only works where they are in their release.
    pub status: Option<ReleaseStatus>,
    /// Only works with these genres, each one of [`crate::Tracker::genres`],
    /// matched as the tracker matches a list of genres.
    pub genres: Vec<String>,
    /// Only works with these tags, each one of [`crate::Tracker::tags`],
    /// matched as the tracker matches a list of tags.
    pub tags: Vec<String>,
    /// Only works that started this year, or with [`Self::season`], whose
    /// season is in this year.
    pub year: Option<u16>,
    /// Only works of this season (anime; needs [`Self::year`]).
    pub season: Option<Season>,
    /// Only works of any of these formats, each of the query's kind.
    /// Narrows on top of [`Self::format`].
    pub formats: Vec<MediaFormat>,
    /// Only works in any of these places of their release. Narrows on
    /// top of [`Self::status`].
    pub statuses: Vec<ReleaseStatus>,
    /// Leaves out works with any of these genres, named as
    /// [`Self::genres`] names them.
    pub genres_excluded: Vec<String>,
    /// Leaves out works with any of these tags, named as [`Self::tags`]
    /// names them.
    pub tags_excluded: Vec<String>,
    /// Only works from this country.
    pub country: Option<Country>,
    /// Only works adapted from any of these.
    pub sources: Vec<crate::SourceMaterial>,
    /// Only works that started in these years, both ends included. With
    /// [`Self::year`] too, both must hold.
    pub years: CountRange,
    /// Only works with this many episodes (anime).
    pub episodes: CountRange,
    /// Only works whose episodes last this many minutes (anime).
    pub duration: CountRange,
    /// Only works with this many chapters (manga).
    pub chapters: CountRange,
    /// Only works with this many volumes (manga).
    pub volumes: CountRange,
    /// The tags of [`Self::tags`] count only where they rank at least
    /// this, 0 to 100.
    pub min_tag_rank: Option<u8>,
    /// Only works in the logged-in user's lists (`true`), or only works
    /// not in them (`false`). Needs a token.
    pub on_list: Option<bool>,
    /// Only these works; empty matches nothing. What a studio's works
    /// are narrowed by, from [`crate::Tracker::studio_media`].
    pub ids: Option<Vec<RemoteId>>,
}

/// A span of counts, both ends included; an end left `None` is open.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct CountRange {
    /// The least, if any.
    pub min: Option<u32>,
    /// The most, if any.
    pub max: Option<u32>,
}

impl CountRange {
    /// Whether neither end is set.
    #[must_use]
    pub fn is_open(self) -> bool {
        self.min.is_none() && self.max.is_none()
    }
}

/// A country works come from, of those Discover narrows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Country {
    /// Japan.
    Japan,
    /// South Korea.
    SouthKorea,
    /// China.
    China,
    /// Taiwan.
    Taiwan,
}

/// A studio, by the tracker's id.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct StudioId(pub u64);

/// A company behind a work, as a work's page names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Studio {
    /// Its id, for the list of its works.
    pub id: StudioId,
    /// Its name, one line.
    pub name: String,
}

/// A Discover list, filtered and paginated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseQuery {
    /// Anime or manga; `None` mixes both in one list, in the list's
    /// order. A format or a season narrows it to that format's kind or
    /// to anime.
    pub kind: Option<MediaKind>,
    /// Which list.
    pub list: DiscoverList,
    /// What narrows it.
    pub filters: DiscoverFilters,
    /// Adult works in or out.
    pub adult: AdultContent,
    /// Which page.
    pub page: PageRequest,
}

/// A genre a Discover list can be narrowed by.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Genre {
    /// Its name exactly as the tracker sent it, which is what
    /// [`DiscoverFilters::genres`] takes.
    pub name: String,
    /// The name made safe to show: one line, free of invisible
    /// characters.
    pub label: String,
    /// Every work in it is adult: a filter for it shows nothing while
    /// adult works are excluded.
    pub adult_only: bool,
}

/// A tag a Discover list can be narrowed by: finer than a genre, as
/// "Time Skip" or "Female Protagonist".
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Tag {
    /// Its name exactly as the tracker sent it, which is what
    /// [`DiscoverFilters::tags`] takes.
    pub name: String,
    /// The name made safe to show: one line, free of invisible
    /// characters.
    pub label: String,
    /// The group the tracker files it under, if any.
    pub category: Option<String>,
    /// The tag marks adult works: it is never offered, nor sent, while
    /// adult works are excluded.
    pub adult: bool,
}

/// A span of time: from `start` included to `end` excluded, in seconds
/// since the Unix epoch (UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub struct TimeRange {
    /// First second included.
    pub start: u64,
    /// First second after the range.
    pub end: u64,
}

/// Whose works an airing schedule covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiringScope {
    /// Everything that airs.
    All,
    /// Only these works, e.g. the user's list from [`Self::from_list`].
    /// Empty means no results. An adapter that takes fewer works per
    /// request reads the same page of each chunk and merges them by time,
    /// so the order holds within a page, not across pages, and a page
    /// over N chunks can hold up to N × `per_page` items.
    Media(Vec<RemoteId>),
}

impl AiringScope {
    /// The anime of the user's list, leaving out the completed and the
    /// dropped ones.
    #[must_use]
    pub fn from_list(entries: &[ListEntry]) -> Self {
        let mut ids: Vec<RemoteId> = entries
            .iter()
            .filter(|e| e.media.kind == MediaKind::Anime)
            .filter(|e| !matches!(e.status, ListStatus::Completed | ListStatus::Dropped))
            .map(|e| e.media.id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Self::Media(ids)
    }
}

/// An airing schedule request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiringQuery {
    /// When.
    pub range: TimeRange,
    /// Whose.
    pub scope: AiringScope,
    /// Adult works in or out. The schedule cannot be filtered at the
    /// source, so they are left out of each page after it arrives, with
    /// every episode whose work is missing or has no adult flag.
    pub adult: AdultContent,
    /// Which page.
    pub page: PageRequest,
}

/// One episode in the airing schedule.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AiringEpisode {
    /// The work.
    pub media_id: RemoteId,
    /// The episode's number.
    pub episode: u32,
    /// When it airs, in seconds since the Unix epoch (UTC).
    pub airing_at: u64,
    /// What the work's card shows; `None` if the tracker sent no work.
    pub card: Option<MediaCard>,
    /// The work's wide banner, if the tracker has one: what the
    /// schedule's episode cards show.
    pub banner: Option<ImageUrl>,
}

impl AiringEpisode {
    /// The first episode.
    #[must_use]
    pub fn is_premiere(&self) -> bool {
        self.episode == 1
    }

    /// The last episode, when the episode count is known.
    #[must_use]
    pub fn is_finale(&self) -> bool {
        self.card
            .as_ref()
            .and_then(|c| c.media.episodes)
            .is_some_and(|n| n > 0 && n == self.episode)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Progress, Title};

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn seasons_are_calendar_quarters_of_their_own_year() {
        let s = |y, m| SeasonYear::of_month(y, m).map(|s| (s.season, s.year));
        assert_eq!(s(2031, 1), Some((Season::Winter, 2031)));
        assert_eq!(s(2031, 3), Some((Season::Winter, 2031)));
        assert_eq!(s(2031, 4), Some((Season::Spring, 2031)));
        assert_eq!(s(2031, 6), Some((Season::Spring, 2031)));
        assert_eq!(s(2031, 7), Some((Season::Summer, 2031)));
        assert_eq!(s(2031, 9), Some((Season::Summer, 2031)));
        assert_eq!(s(2031, 10), Some((Season::Fall, 2031)));
        assert_eq!(s(2031, 12), Some((Season::Fall, 2031)));
        assert_eq!(s(u16::MAX, 12), Some((Season::Fall, u16::MAX)));
        assert_eq!(s(2031, 0), None);
        assert_eq!(s(2031, 13), None);
    }

    #[test]
    fn the_season_of_a_moment_uses_the_utc_calendar() {
        let s = |t| SeasonYear::at(at(t)).map(|s| (s.season, s.year));
        assert_eq!(s(0), Some((Season::Winter, 1970)));
        // 2026-03-31T23:59:59Z and the next second, 2026-04-01.
        assert_eq!(s(1_775_001_599), Some((Season::Winter, 2026)));
        assert_eq!(s(1_775_001_600), Some((Season::Spring, 2026)));
        // 2028-02-29 (a leap day) and 2028-12-01.
        assert_eq!(s(1_835_395_200), Some((Season::Winter, 2028)));
        assert_eq!(s(1_859_241_600), Some((Season::Fall, 2028)));
        // 2026-12-31T23:59:59Z and the next second, 2027-01-01.
        assert_eq!(s(1_798_761_599), Some((Season::Fall, 2026)));
        assert_eq!(s(1_798_761_600), Some((Season::Winter, 2027)));
        assert_eq!(SeasonYear::at(UNIX_EPOCH - Duration::from_secs(1)), None);
    }

    #[test]
    fn formats_know_their_kind() {
        assert_eq!(MediaFormat::Ona.kind(), MediaKind::Anime);
        assert_eq!(MediaFormat::Music.kind(), MediaKind::Anime);
        assert_eq!(MediaFormat::OneShot.kind(), MediaKind::Manga);
        assert_eq!(MediaFormat::Novel.kind(), MediaKind::Manga);
    }

    fn media(id: u64, kind: MediaKind, episodes: Option<u32>) -> Media {
        Media {
            id: RemoteId(id),
            kind,
            title: Title::default(),
            synonyms: Vec::new(),
            episodes,
            chapters: None,
            volumes: None,
            start_year: None,
            is_adult: Some(false),
        }
    }

    fn card(episodes: Option<u32>) -> MediaCard {
        MediaCard {
            media: media(7, MediaKind::Anime, episodes),
            format: None,
            status: None,
            season: None,
            season_year: None,
            genres: Vec::new(),
            average_score: None,
            cover: CoverImages::default(),
            next_airing: None,
        }
    }

    #[test]
    fn premieres_and_finales_are_marked() {
        let ep = |episode, episodes| AiringEpisode {
            media_id: RemoteId(7),
            episode,
            airing_at: 0,
            card: Some(card(episodes)),
            banner: None,
        };
        assert!(ep(1, Some(12)).is_premiere());
        assert!(!ep(1, Some(12)).is_finale());
        assert!(ep(12, Some(12)).is_finale());
        assert!(!ep(12, Some(12)).is_premiere());
        assert!(!ep(11, Some(12)).is_finale());
        // A single-episode work: both.
        assert!(ep(1, Some(1)).is_premiere() && ep(1, Some(1)).is_finale());
        // Unknown count, or no card: never a finale.
        assert!(!ep(12, None).is_finale());
        let mut bare = ep(12, Some(12));
        bare.card = None;
        assert!(!bare.is_finale());
        assert!(!ep(0, Some(0)).is_finale());
    }

    #[test]
    fn the_list_scope_keeps_unfinished_anime_once() {
        let entry = |id, kind, status| ListEntry {
            entry_id: None,
            media: media(id, kind, None),
            status,
            progress: Progress::default(),
            score: None,
            format_score: None,
            updated_at: None,
            custom_lists: Vec::new(),
            hidden_from_status_lists: false,
            details: crate::EntryDetails::default(),
            cover: None,
            cover_color: None,
            banner: None,
        };
        let entries = [
            entry(3, MediaKind::Anime, ListStatus::Current),
            entry(1, MediaKind::Anime, ListStatus::Planning),
            entry(2, MediaKind::Anime, ListStatus::Completed),
            entry(4, MediaKind::Anime, ListStatus::Dropped),
            entry(5, MediaKind::Manga, ListStatus::Current),
            entry(6, MediaKind::Anime, ListStatus::Paused),
            entry(7, MediaKind::Anime, ListStatus::Repeating),
            entry(3, MediaKind::Anime, ListStatus::Current),
        ];
        assert_eq!(
            AiringScope::from_list(&entries),
            AiringScope::Media(vec![RemoteId(1), RemoteId(3), RemoteId(6), RemoteId(7)])
        );
    }

    #[test]
    fn pages_count_from_one() {
        let p = PageRequest::first(20);
        assert_eq!(
            p,
            PageRequest {
                page: 1,
                per_page: 20
            }
        );
        assert_eq!(p.next().page, 2);
        assert_eq!(
            PageRequest {
                page: u32::MAX,
                per_page: 1
            }
            .next()
            .page,
            u32::MAX
        );
        let e: ResultPage<()> = ResultPage::empty(3);
        assert!(e.items.is_empty() && !e.has_next && e.page == 3);
    }

    #[test]
    fn the_new_filter_parts_round_trip_through_json() {
        let range = CountRange {
            min: Some(12),
            max: None,
        };
        let studio = Studio {
            id: StudioId(41),
            name: "Hillside Works".into(),
        };
        let json = serde_json::to_string(&(range, Country::SouthKorea, &studio)).unwrap();
        let back: (CountRange, Country, Studio) = serde_json::from_str(&json).unwrap();
        assert_eq!(back, (range, Country::SouthKorea, studio));
    }
}
