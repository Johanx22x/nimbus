// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only catalogue queries: a work's page, search, Discover lists,
//! genres and the airing schedule. Schema facts behind them are in
//! `docs/spikes/s4.md`, "Catalogue reads".

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Client, MAX_SEARCH_LEN, WireEntry, WireFuzzyDate, WireMedia, kind_name, queries};
use crate::{
    AccessToken, AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery, CountRange,
    Country, CoverImages, DiscoverList, DiscoverSort, Error, Genre, ImageUrl, Media, MediaCard,
    MediaDetails, MediaFormat, MediaKind, NextAiring, PageRequest, ReleaseStatus, RemoteId,
    ResultPage, Rgb, SearchQuery, Season, StudioId, Tag, TimeRange, TitleOrder,
    error::clean,
    text::{MAX_GENRE_CHARS, MAX_LABELS, label, plain_text},
};

/// The hosts image URLs may point to: the tracker's image host, the only
/// one its responses used when this was measured (2026-12-18). An image
/// on any other host is dropped.
pub const IMAGE_HOSTS: &[&str] = &["s4.anilist.co"];

/// Most results per page: the tracker silently caps larger pages at this
/// (measured).
pub const MAX_PER_PAGE: u8 = 50;

/// Most works in one airing request (the documented limit of
/// `mediaId_in`).
pub const MAX_AIRING_MEDIA: usize = 10_000;

/// Longest genre name sent, in characters.
pub const MAX_GENRE_LEN: usize = 64;

/// Most genres kept from the tracker's list (it had 19 when measured).
pub const MAX_GENRES: usize = 100;

/// Most tags kept from the tracker's list.
pub const MAX_TAGS: usize = 2_000;

/// Most genres, and most tags, one Discover read narrows by.
pub const MAX_FILTER_NAMES: usize = 20;

/// Most works one Discover read is narrowed to by id. The tracker took
/// 161 at once when measured (2026-12-18); larger lists were not tried.
pub const MAX_IDS: usize = 2_000;

/// Most results per page of a studio's works: the tracker caps those
/// pages at this (measured).
pub const MAX_STUDIO_PER_PAGE: u8 = 25;

/// The highest count a range may bound, well over any work's.
const MAX_COUNT: u32 = 100_000;

/// The tracker's country codes for the countries Discover narrows by.
pub(crate) const COUNTRIES: [(&str, Country); 4] = [
    ("JP", Country::Japan),
    ("KR", Country::SouthKorea),
    ("CN", Country::China),
    ("TW", Country::Taiwan),
];

/// Every argument of `Page.media` a Discover read sends, for the schema
/// check: a new name or a dropped one is drift.
#[cfg(test)]
pub(crate) const MEDIA_ARGS_USED: [&str; 30] = [
    "type",
    "search",
    "sort",
    "format",
    "format_in",
    "status",
    "status_in",
    "status_not",
    "genre_in",
    "genre_not_in",
    "tag_in",
    "tag_not_in",
    "minimumTagRank",
    "season",
    "seasonYear",
    "startDate_greater",
    "startDate_lesser",
    "countryOfOrigin",
    "source_in",
    "episodes_greater",
    "episodes_lesser",
    "duration_greater",
    "duration_lesser",
    "chapters_greater",
    "chapters_lesser",
    "volumes_greater",
    "volumes_lesser",
    "onList",
    "id_in",
    "isAdult",
];

/// The tracker's genres whose works are all adult (measured 2026-12-18:
/// the tracker files its adult works under this genre alone).
const ADULT_ONLY_GENRES: &[&str] = &["Hentai"];

/// The tracker's `MediaFormat` values.
pub(crate) const FORMATS: [(&str, MediaFormat); 10] = [
    ("TV", MediaFormat::Tv),
    ("TV_SHORT", MediaFormat::TvShort),
    ("MOVIE", MediaFormat::Movie),
    ("SPECIAL", MediaFormat::Special),
    ("OVA", MediaFormat::Ova),
    ("ONA", MediaFormat::Ona),
    ("MUSIC", MediaFormat::Music),
    ("MANGA", MediaFormat::Manga),
    ("NOVEL", MediaFormat::Novel),
    ("ONE_SHOT", MediaFormat::OneShot),
];

/// The tracker's `MediaStatus` values.
pub(crate) const RELEASE_STATUSES: [(&str, ReleaseStatus); 5] = [
    ("FINISHED", ReleaseStatus::Finished),
    ("RELEASING", ReleaseStatus::Releasing),
    ("NOT_YET_RELEASED", ReleaseStatus::NotYetReleased),
    ("CANCELLED", ReleaseStatus::Cancelled),
    ("HIATUS", ReleaseStatus::Hiatus),
];

/// The tracker's `MediaSeason` values.
pub(crate) const SEASONS: [(&str, Season); 4] = [
    ("WINTER", Season::Winter),
    ("SPRING", Season::Spring),
    ("SUMMER", Season::Summer),
    ("FALL", Season::Fall),
];

// Sort orders. Each ends in the id, so pages do not shift between
// requests when the earlier keys tie.
const SORT_SEARCH: &[&str] = &["SEARCH_MATCH", "ID"];
const SORT_TRENDING: &[&str] = &["TRENDING_DESC", "POPULARITY_DESC", "ID"];
const SORT_POPULAR: &[&str] = &["POPULARITY_DESC", "ID"];
const SORT_TOP: &[&str] = &["SCORE_DESC", "POPULARITY_DESC", "ID"];
const SORT_NEWEST: &[&str] = &["START_DATE_DESC", "ID"];
const SORT_ROMAJI: &[&str] = &["TITLE_ROMAJI", "ID"];
const SORT_ENGLISH: &[&str] = &["TITLE_ENGLISH", "ID"];
const SORT_NATIVE: &[&str] = &["TITLE_NATIVE", "ID"];
const SORT_AIRING: &[&str] = &["TIME", "ID"];
// A studio's works, the best known first, so a list cut short keeps them.
const SORT_STUDIO: &[&str] = &["POPULARITY_DESC", "ID"];

/// Every `MediaSort` value sent, for the schema check.
#[cfg(test)]
pub(crate) const MEDIA_SORTS_USED: [&[&str]; 9] = [
    SORT_STUDIO,
    SORT_SEARCH,
    SORT_TRENDING,
    SORT_POPULAR,
    SORT_TOP,
    SORT_NEWEST,
    SORT_ROMAJI,
    SORT_ENGLISH,
    SORT_NATIVE,
];
/// Every `AiringSort` value sent, for the schema check.
#[cfg(test)]
pub(crate) const AIRING_SORTS_USED: &[&str] = SORT_AIRING;

/// The `MediaSort` values of `sort`.
fn sort_of(sort: DiscoverSort) -> &'static [&'static str] {
    match sort {
        DiscoverSort::Trending => SORT_TRENDING,
        DiscoverSort::Popularity => SORT_POPULAR,
        DiscoverSort::Score => SORT_TOP,
        DiscoverSort::Newest => SORT_NEWEST,
        DiscoverSort::Title(TitleOrder::Romaji) => SORT_ROMAJI,
        DiscoverSort::Title(TitleOrder::English) => SORT_ENGLISH,
        DiscoverSort::Title(TitleOrder::Native) => SORT_NATIVE,
        DiscoverSort::Relevance => SORT_SEARCH,
    }
}

/// A genre or tag name as sent: one the tracker could have listed.
fn filter_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_GENRE_LEN
        && !name.chars().any(char::is_control)
}

/// The search text as sent: trimmed, not empty, not too long.
fn search_text(text: &str) -> Result<&str, Error> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::Invalid("empty search"));
    }
    if text.chars().count() > MAX_SEARCH_LEN {
        return Err(Error::Invalid("search text too long"));
    }
    Ok(text)
}

fn name_of<T: PartialEq + Copy>(table: &[(&'static str, T)], v: T) -> &'static str {
    table.iter().find(|(_, t)| *t == v).map_or("", |(n, _)| n)
}

/// `None` for a value this adapter does not know yet (the schema check
/// reports new ones), so a new value never breaks a whole response.
pub(super) fn parse_in<T: Copy>(table: &[(&str, T)], s: Option<&str>) -> Option<T> {
    let s = s?;
    table.iter().find(|(n, _)| *n == s).map(|(_, t)| *t)
}

// Wire types.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCover {
    extra_large: Option<String>,
    large: Option<String>,
    medium: Option<String>,
    color: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireNextAiring {
    airing_at: Option<i64>,
    episode: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WireCard {
    #[serde(flatten)]
    media: WireMedia,
    format: Option<String>,
    status: Option<String>,
    season: Option<String>,
    season_year: Option<i64>,
    weighted_score: Option<i64>,
    genres: Option<Vec<Option<String>>>,
    cover_image: Option<WireCover>,
    next_airing_episode: Option<WireNextAiring>,
}

/// The fields of a work's page beyond its card.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDetails {
    description: Option<String>,
    banner_image: Option<String>,
    start_date: Option<WireFuzzyDate>,
    end_date: Option<WireFuzzyDate>,
    media_list_entry: Option<WireEntry>,
    updated_at: Option<i64>,
    is_favourite: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WirePageInfo {
    pub(super) has_next_page: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAiring {
    airing_at: i64,
    episode: i64,
    media_id: u64,
    media: Option<WireAiringMedia>,
}

/// The work an episode belongs to: its card, and its banner for the
/// schedule's episode cards.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAiringMedia {
    #[serde(flatten)]
    card: WireCard,
    banner_image: Option<String>,
}

/// The image at `raw`, if it passes [`ImageUrl::parse`] for
/// [`IMAGE_HOSTS`].
pub(super) fn image(raw: Option<&str>) -> Option<ImageUrl> {
    ImageUrl::parse(raw?, IMAGE_HOSTS)
}

fn non_negative(v: i64, what: &str) -> Result<u64, Error> {
    u64::try_from(v).map_err(|_| Error::Decode(format!("negative {what}")))
}

fn u32_field(v: i64, what: &str) -> Result<u32, Error> {
    u32::try_from(v).map_err(|_| Error::Decode(format!("{what} out of range")))
}

/// Whether a work may be shown under `adult`: when adult works are left
/// out, only a work the tracker marks as not adult is kept.
pub(super) fn allowed(media: &Media, adult: AdultContent) -> bool {
    adult == AdultContent::Include || media.is_adult == Some(false)
}

impl WireCard {
    pub(super) fn into_card(self, expected: MediaKind) -> Result<MediaCard, Error> {
        let cover = self
            .cover_image
            .map_or_else(CoverImages::default, |c| CoverImages {
                extra_large: image(c.extra_large.as_deref()),
                large: image(c.large.as_deref()),
                medium: image(c.medium.as_deref()),
                color: c.color.as_deref().and_then(Rgb::parse_hex),
            });
        // A next episode that cannot be read is no next episode, rather
        // than a reason to lose the whole card.
        let next_airing = match self.next_airing_episode {
            Some(WireNextAiring {
                airing_at: Some(at),
                episode: Some(ep),
            }) => match (u32::try_from(ep), u64::try_from(at)) {
                (Ok(episode), Ok(airing_at)) => Some(NextAiring { episode, airing_at }),
                _ => None,
            },
            _ => None,
        };
        Ok(MediaCard {
            media: self.media.into_media(expected)?,
            format: parse_in(&FORMATS, self.format.as_deref()),
            status: parse_in(&RELEASE_STATUSES, self.status.as_deref()),
            season: parse_in(&SEASONS, self.season.as_deref()),
            season_year: self.season_year.and_then(|y| u16::try_from(y).ok()),
            genres: self
                .genres
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .map(|g| label(&g, MAX_GENRE_CHARS))
                .filter(|g| !g.is_empty())
                .take(MAX_LABELS)
                .collect(),
            average_score: self
                .weighted_score
                .and_then(|s| u8::try_from(s).ok())
                .filter(|s| *s <= 100),
            cover,
            next_airing,
        })
    }
}

/// `data.Page` of a paginated response. The items stay raw, so that one
/// malformed item is skipped instead of failing the page.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PageData {
    page: Option<WirePage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePage {
    page_info: Option<WirePageInfo>,
    media: Option<Vec<Value>>,
    airing_schedules: Option<Vec<Value>>,
}

impl WirePage {
    fn has_next(&self) -> bool {
        self.page_info
            .as_ref()
            .and_then(|p| p.has_next_page)
            .unwrap_or(false)
    }
}

/// Decodes each item with `f`, which returns `Ok(None)` for an item to
/// leave out. Nulls are left out; items that fail are left out and
/// counted.
pub(super) fn decode_items<T>(
    items: Option<Vec<Value>>,
    mut f: impl FnMut(Value) -> Result<Option<T>, Error>,
) -> (Vec<T>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0;
    for v in items.unwrap_or_default() {
        if v.is_null() {
            continue;
        }
        match f(v) {
            Ok(Some(t)) => out.push(t),
            Ok(None) => {}
            Err(_) => skipped += 1,
        }
    }
    (out, skipped)
}

pub(super) fn from_value<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, Error> {
    serde_json::from_value(v).map_err(|e| Error::Decode(clean(&e.to_string())))
}

pub(super) fn check_page(p: PageRequest) -> Result<(), Error> {
    if p.page == 0 || i32::try_from(p.page).is_err() {
        return Err(Error::Invalid("page numbers start at 1"));
    }
    if p.per_page == 0 || p.per_page > MAX_PER_PAGE {
        return Err(Error::Invalid("page size out of range"));
    }
    Ok(())
}

/// The page variables, with the type unless the list mixes both.
fn page_vars(p: PageRequest, kind: Option<MediaKind>) -> Map<String, Value> {
    let mut vars = Map::new();
    vars.insert("page".into(), json!(p.page));
    vars.insert("perPage".into(), json!(p.per_page));
    if let Some(kind) = kind {
        vars.insert("type".into(), json!(kind_name(kind)));
    }
    vars
}

fn adult_var(vars: &mut Map<String, Value>, adult: AdultContent) {
    // Left out, not sent as null, to include adult works.
    if adult == AdultContent::Exclude {
        vars.insert("isAdult".into(), json!(false));
    }
}

fn sort_var(vars: &mut Map<String, Value>, sort: &[&str]) {
    vars.insert("sort".into(), json!(sort));
}

/// The bounds of `range` as the tracker's exclusive `_greater` and
/// `_lesser` arguments.
fn count_vars(
    vars: &mut Map<String, Value>,
    range: CountRange,
    above: &str,
    below: &str,
) -> Result<(), Error> {
    if [range.min, range.max]
        .iter()
        .flatten()
        .any(|n| *n > MAX_COUNT)
    {
        return Err(Error::Invalid("a count out of range"));
    }
    if let (Some(lo), Some(hi)) = (range.min, range.max)
        && lo > hi
    {
        return Err(Error::Invalid("an empty range of counts"));
    }
    // At least 0 is no bound at all.
    if let Some(lo) = range.min.filter(|n| *n > 0) {
        vars.insert(above.into(), json!(lo - 1));
    }
    if let Some(hi) = range.max {
        vars.insert(below.into(), json!(hi + 1));
    }
    Ok(())
}

/// The variables of the advanced Discover filters: country, sources,
/// counts, tag rank, the list filter and the ids. Returns false when the
/// filters can match nothing, so nothing need be sent.
fn advanced_vars(
    vars: &mut Map<String, Value>,
    f: &crate::DiscoverFilters,
    token: Option<&AccessToken>,
) -> Result<bool, Error> {
    if let Some(country) = f.country {
        vars.insert("country".into(), json!(name_of(&COUNTRIES, country)));
    }
    if !f.sources.is_empty() {
        let names: Vec<&str> = f
            .sources
            .iter()
            .map(|s| name_of(&super::details::SOURCES, *s))
            .collect();
        vars.insert("sources".into(), json!(names));
    }
    for (range, above, below) in [
        (f.episodes, "episodesAbove", "episodesBelow"),
        (f.duration, "durationAbove", "durationBelow"),
        (f.chapters, "chaptersAbove", "chaptersBelow"),
        (f.volumes, "volumesAbove", "volumesBelow"),
    ] {
        count_vars(vars, range, above, below)?;
    }
    if let Some(rank) = f.min_tag_rank {
        if rank > 100 {
            return Err(Error::Invalid("a tag rank is a percentage"));
        }
        vars.insert("minTagRank".into(), json!(rank));
    }
    if let Some(on) = f.on_list {
        if token.is_none() {
            return Err(Error::Invalid("the list filter needs a login"));
        }
        vars.insert("onList".into(), json!(on));
    }
    if let Some(ids) = &f.ids {
        if ids.is_empty() {
            return Ok(false);
        }
        if ids.len() > MAX_IDS {
            return Err(Error::Invalid("too many works to narrow by"));
        }
        let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
        vars.insert("ids".into(), json!(ids));
    }
    Ok(true)
}

/// The format and release status variables of `q`, `status` being the
/// one its list sets or the filters ask, in the order `sort`.
fn release_vars(
    vars: &mut Map<String, Value>,
    q: &BrowseQuery,
    status: Option<ReleaseStatus>,
    sort: DiscoverSort,
) -> Result<(), Error> {
    let f = &q.filters;
    if matches!(q.list, DiscoverList::Upcoming)
        && f.statuses
            .iter()
            .any(|s| *s != ReleaseStatus::NotYetReleased)
    {
        return Err(Error::Invalid("the upcoming list sets its own status"));
    }
    if let Some(status) = status {
        vars.insert("status".into(), json!(name_of(&RELEASE_STATUSES, status)));
    } else if sort == DiscoverSort::Newest && f.statuses.is_empty() {
        // Announced works carry start dates to come: the newest list is
        // of works already out.
        vars.insert("statusNot".into(), json!("NOT_YET_RELEASED"));
    }
    if !f.statuses.is_empty() {
        let names: Vec<&str> = f
            .statuses
            .iter()
            .map(|s| name_of(&RELEASE_STATUSES, *s))
            .collect();
        vars.insert("statuses".into(), json!(names));
    }
    for format in f.format.iter().chain(&f.formats) {
        if q.kind.is_some_and(|k| format.kind() != k) {
            return Err(Error::Invalid("the format belongs to the other kind"));
        }
    }
    if let Some(format) = f.format {
        vars.insert("format".into(), json!(name_of(&FORMATS, format)));
    }
    if !f.formats.is_empty() {
        let names: Vec<&str> = f.formats.iter().map(|x| name_of(&FORMATS, *x)).collect();
        vars.insert("formats".into(), json!(names));
    }
    Ok(())
}

/// The season and start date variables of `q`, `season` being the one
/// its list sets or the filters ask, with its year.
fn date_vars(
    vars: &mut Map<String, Value>,
    q: &BrowseQuery,
    season: Option<(Season, Option<u16>)>,
) -> Result<(), Error> {
    let f = &q.filters;
    let years = [f.year, season.and_then(|(_, y)| y)];
    let range_years = [f.years.min, f.years.max].map(|y| y.and_then(|y| u16::try_from(y).ok()));
    if years.iter().flatten().any(|y| !(1..=9999).contains(y))
        || [f.years.min, f.years.max]
            .iter()
            .flatten()
            .any(|y| !(1..=9999).contains(y))
    {
        return Err(Error::Invalid("year out of range"));
    }
    if let (Some(lo), Some(hi)) = (f.years.min, f.years.max)
        && lo > hi
    {
        return Err(Error::Invalid("an empty range of years"));
    }
    match season {
        Some((_, None)) => return Err(Error::Invalid("a season needs a year")),
        Some(_) if q.kind == Some(MediaKind::Manga) => {
            return Err(Error::Invalid("seasons are for anime"));
        }
        // The season and year as picked: the app counts seasons as
        // calendar quarters (ADR-0015).
        Some((s, Some(y))) => {
            vars.insert("season".into(), json!(name_of(&SEASONS, s)));
            vars.insert("seasonYear".into(), json!(y));
        }
        None => {}
    }
    // Started in the year, and in the range of years, both: dates
    // are YYYYMMDD with unknown parts as zero, and both bounds are
    // exclusive. A season's year is sent as its own.
    let year = f.year.filter(|_| season.is_none());
    let from = year.into_iter().chain(range_years[0]).max();
    let to = year.into_iter().chain(range_years[1]).min();
    if let Some(y) = from {
        vars.insert("startAfter".into(), json!(u32::from(y) * 10_000 - 1));
    }
    if let Some(y) = to {
        vars.insert("startBefore".into(), json!(u32::from(y) * 10_000 + 9_999));
    }
    Ok(())
}

impl Client {
    pub(super) fn read_details(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<MediaDetails, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media: Option<Value>,
        }
        let d: Data = self.run(
            queries::MEDIA_DETAILS,
            &json!({ "id": id.0, "type": kind_name(kind) }),
            token,
        )?;
        let v = d.media.filter(|v| !v.is_null()).ok_or(Error::NotFound)?;
        let decode = |e: serde_json::Error| Error::Decode(clean(&e.to_string()));
        let card = WireCard::deserialize(&v).map_err(decode)?.into_card(kind)?;
        if !allowed(&card.media, adult) {
            return Err(Error::AdultHidden);
        }
        let more = WireDetails::deserialize(&v).map_err(decode)?;
        let list_entry = match more.media_list_entry {
            Some(e) => e.into_entry(kind)?,
            None => None,
        };
        Ok(MediaDetails {
            card,
            synopsis: more
                .description
                .map(|d| plain_text(&d))
                .filter(|d| !d.is_empty()),
            banner: image(more.banner_image.as_deref()),
            started: more.start_date.and_then(WireFuzzyDate::into_date),
            ended: more.end_date.and_then(WireFuzzyDate::into_date),
            list_entry,
            // Only the token's account has favourites; without one the
            // flag says nothing.
            favourite: token.and(more.is_favourite),
            updated_at: more.updated_at.and_then(|t| u64::try_from(t).ok()),
        })
    }

    pub(super) fn read_search_page(
        &self,
        token: Option<&AccessToken>,
        q: &SearchQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        check_page(q.page)?;
        let text = search_text(&q.text)?;
        let mut vars = page_vars(q.page, Some(q.kind));
        vars.insert("search".into(), json!(text));
        sort_var(&mut vars, SORT_SEARCH);
        adult_var(&mut vars, q.adult);
        self.media_page(token, Some(q.kind), q.page, q.adult, vars)
    }
    pub(super) fn read_browse(
        &self,
        token: Option<&AccessToken>,
        q: &BrowseQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        check_page(q.page)?;
        let mut vars = page_vars(q.page, q.kind);
        let f = &q.filters;
        let mut season = f.season.map(|s| (s, f.year));
        let mut status = f.status;
        let list_sort = match q.list {
            DiscoverList::Trending | DiscoverList::Browse => DiscoverSort::Trending,
            DiscoverList::PopularInSeason(sy) => {
                if f.season.is_some() || f.year.is_some() {
                    return Err(Error::Invalid("the seasonal list sets its own season"));
                }
                season = Some((sy.season, Some(sy.year)));
                DiscoverSort::Popularity
            }
            DiscoverList::Upcoming => {
                if status.is_some_and(|s| s != ReleaseStatus::NotYetReleased) {
                    return Err(Error::Invalid("the upcoming list sets its own status"));
                }
                status = Some(ReleaseStatus::NotYetReleased);
                DiscoverSort::Popularity
            }
            DiscoverList::AllTimeTop => DiscoverSort::Score,
        };
        let sort = f.sort.unwrap_or(list_sort);
        match &f.search {
            Some(text) => {
                vars.insert("search".into(), json!(search_text(text)?));
            }
            None if sort == DiscoverSort::Relevance => {
                return Err(Error::Invalid("sorting by relevance needs a search"));
            }
            None => {}
        }
        sort_var(&mut vars, sort_of(sort));
        release_vars(&mut vars, q, status, sort)?;
        if !advanced_vars(&mut vars, f, token)? {
            return Ok(ResultPage::empty(q.page.page));
        }
        for (names, var, bad) in [
            (&f.genres, "genres", "bad genre name"),
            (&f.tags, "tags", "bad tag name"),
            (&f.genres_excluded, "genresNot", "bad genre name"),
            (&f.tags_excluded, "tagsNot", "bad tag name"),
        ] {
            if names.is_empty() {
                continue;
            }
            if names.len() > MAX_FILTER_NAMES {
                return Err(Error::Invalid("too many genres or tags"));
            }
            if !names.iter().all(|n| filter_name(n)) {
                return Err(Error::Invalid(bad));
            }
            vars.insert(var.into(), json!(names));
        }
        self.check_adult_names(q)?;
        date_vars(&mut vars, q, season)?;
        adult_var(&mut vars, q.adult);
        self.media_page(token, q.kind, q.page, q.adult, vars)
    }

    /// Adult works are out: a genre that holds nothing else, or a tag the
    /// last tag read marked adult, is never asked for, whatever the caller
    /// sent.
    fn check_adult_names(&self, q: &BrowseQuery) -> Result<(), Error> {
        if q.adult == AdultContent::Include {
            return Ok(());
        }
        let f = &q.filters;
        if f.genres
            .iter()
            .any(|g| ADULT_ONLY_GENRES.iter().any(|a| a.eq_ignore_ascii_case(g)))
        {
            return Err(Error::Invalid(
                "an adult-only genre while adult works are out",
            ));
        }
        let adult = self
            .adult_tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if f.tags.iter().any(|t| adult.contains(t)) {
            return Err(Error::Invalid("an adult tag while adult works are out"));
        }
        Ok(())
    }

    fn media_page(
        &self,
        token: Option<&AccessToken>,
        kind: Option<MediaKind>,
        page: PageRequest,
        adult: AdultContent,
        vars: Map<String, Value>,
    ) -> Result<ResultPage<MediaCard>, Error> {
        let d: PageData = self.run(queries::MEDIA_PAGE, &Value::Object(vars), token)?;
        let Some(p) = d.page else {
            return Err(Error::Decode("no page in the response".into()));
        };
        let has_next = p.has_next();
        // The query already filters; this is the second line of defence.
        let (items, skipped) = decode_items(p.media, |v| {
            let wire = from_value::<WireCard>(v)?;
            // A mixed list has no kind to fall back on: each work must say
            // which it is (an unknown type is refused when decoding).
            let expected = match (kind, wire.media.kind.as_deref()) {
                (Some(kind), _) => kind,
                (None, Some("MANGA")) => MediaKind::Manga,
                (None, Some(_)) => MediaKind::Anime,
                (None, None) => return Err(Error::Decode("a work without a type".into())),
            };
            let card = wire.into_card(expected)?;
            Ok(allowed(&card.media, adult).then_some(card))
        });
        Ok(ResultPage {
            items,
            page: page.page,
            has_next,
            skipped,
        })
    }

    pub(super) fn read_studio_media(
        &self,
        token: Option<&AccessToken>,
        studio: StudioId,
        page: PageRequest,
    ) -> Result<ResultPage<RemoteId>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            studio: Option<WireStudio>,
        }
        #[derive(Deserialize)]
        struct WireStudio {
            media: Option<WireConnection>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WireConnection {
            page_info: Option<WirePageInfo>,
            nodes: Option<Vec<Value>>,
        }
        #[derive(Deserialize)]
        struct WireNode {
            id: u64,
        }
        check_page(page)?;
        if page.per_page > MAX_STUDIO_PER_PAGE {
            return Err(Error::Invalid("page size out of range"));
        }
        let id = i32::try_from(studio.0).map_err(|_| Error::Invalid("studio id out of range"))?;
        let d: Data = self.run(
            queries::STUDIO_MEDIA,
            &json!({
                "id": id,
                "page": page.page,
                "perPage": page.per_page,
                "sort": SORT_STUDIO,
            }),
            token,
        )?;
        let media = d.studio.ok_or(Error::NotFound)?.media;
        let has_next = media
            .as_ref()
            .and_then(|m| m.page_info.as_ref())
            .and_then(|p| p.has_next_page)
            .unwrap_or(false);
        let (items, skipped) = decode_items(media.and_then(|m| m.nodes), |v| {
            Ok(Some(RemoteId(from_value::<WireNode>(v)?.id)))
        });
        Ok(ResultPage {
            items,
            page: page.page,
            has_next,
            skipped,
        })
    }

    pub(super) fn read_genres(&self) -> Result<Vec<Genre>, Error> {
        #[derive(Deserialize)]
        struct Data {
            #[serde(rename = "GenreCollection")]
            genres: Option<Vec<Option<String>>>,
        }
        let d: Data = self.run(queries::GENRES, &json!({}), None)?;
        let mut seen = std::collections::HashSet::new();
        Ok(d.genres
            .unwrap_or_default()
            .into_iter()
            .flatten()
            // The name goes back exactly as it came, so one that could not
            // be sent is left out, and so is one with nothing to show.
            .filter(|g| filter_name(g))
            .filter_map(|name| {
                let shown = label(&name, MAX_GENRE_CHARS);
                (!shown.is_empty()).then(|| Genre {
                    adult_only: ADULT_ONLY_GENRES
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&name)),
                    label: shown,
                    name,
                })
            })
            .filter(|g| seen.insert(g.name.clone()))
            .take(MAX_GENRES)
            .collect())
    }

    pub(super) fn read_tags(&self) -> Result<Vec<Tag>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WireTag {
            name: Option<String>,
            category: Option<String>,
            is_adult: Option<bool>,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(rename = "MediaTagCollection")]
            tags: Option<Vec<Option<WireTag>>>,
        }
        let d: Data = self.run(queries::TAGS, &json!({}), None)?;
        let mut seen = std::collections::HashSet::new();
        let tags: Vec<Tag> = d
            .tags
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                // The name goes back exactly as it came, so one that could
                // not be sent is left out. The label is only for showing.
                let name = t.name?;
                if !filter_name(&name) {
                    return None;
                }
                let shown = label(&name, MAX_GENRE_CHARS);
                if shown.is_empty() {
                    // Nothing to show: not offered.
                    return None;
                }
                let category = t
                    .category
                    .map(|c| label(&c, MAX_GENRE_CHARS))
                    .filter(|c| !c.is_empty());
                Some(Tag {
                    label: shown,
                    name,
                    category,
                    // Unknown is adult: it stays out while adult works do.
                    adult: t.is_adult != Some(false),
                })
            })
            .filter(|t| seen.insert(t.name.clone()))
            .take(MAX_TAGS)
            .collect();
        // Remembered so a browse that leaves adult works out refuses them.
        *self
            .adult_tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = tags
            .iter()
            .filter(|t| t.adult)
            .map(|t| t.name.clone())
            .collect();
        Ok(tags)
    }

    pub(super) fn read_airing(
        &self,
        token: Option<&AccessToken>,
        q: &AiringQuery,
    ) -> Result<ResultPage<AiringEpisode>, Error> {
        check_page(q.page)?;
        let TimeRange { start, end } = q.range;
        if start >= end {
            return Err(Error::Invalid("empty time range"));
        }
        // The tracker's times are 32-bit.
        if i32::try_from(end).is_err() {
            return Err(Error::Invalid("time range out of range"));
        }
        let mut vars = Map::new();
        vars.insert("page".into(), json!(q.page.page));
        vars.insert("perPage".into(), json!(q.page.per_page));
        // Both bounds are exclusive (measured): one second before the
        // start, and the end itself.
        vars.insert("after".into(), json!(i64::try_from(start).unwrap_or(0) - 1));
        vars.insert("before".into(), json!(end));
        sort_var(&mut vars, SORT_AIRING);
        let AiringScope::Media(ids) = &q.scope else {
            return self.airing_page(token, q, vars);
        };
        if ids.is_empty() {
            return Ok(ResultPage::empty(q.page.page));
        }
        // More works than one request takes: the same page of each chunk,
        // merged by time.
        let mut merged = ResultPage::empty(q.page.page);
        for chunk in ids.chunks(MAX_AIRING_MEDIA) {
            let mut vars = vars.clone();
            let ids: Vec<u64> = chunk.iter().map(|id| id.0).collect();
            vars.insert("mediaIds".into(), json!(ids));
            let p = self.airing_page(token, q, vars)?;
            merged.items.extend(p.items);
            merged.has_next |= p.has_next;
            merged.skipped += p.skipped;
        }
        merged
            .items
            .sort_by_key(|e| (e.airing_at, e.media_id, e.episode));
        Ok(merged)
    }

    fn airing_page(
        &self,
        token: Option<&AccessToken>,
        q: &AiringQuery,
        vars: Map<String, Value>,
    ) -> Result<ResultPage<AiringEpisode>, Error> {
        let d: PageData = self.run(queries::AIRING, &Value::Object(vars), token)?;
        let Some(p) = d.page else {
            return Err(Error::Decode("no page in the response".into()));
        };
        let has_next = p.has_next();
        let (items, skipped) = decode_items(p.airing_schedules, |v| {
            let a: WireAiring = from_value(v)?;
            let (card, banner) = match a.media {
                Some(work) => (
                    Some(work.card.into_card(MediaKind::Anime)?),
                    image(work.banner_image.as_deref()),
                ),
                None => (None, None),
            };
            // The schedule cannot be filtered at the source: without a
            // work that says it is not adult, the episode is left out.
            if q.adult == AdultContent::Exclude
                && !card.as_ref().is_some_and(|c| allowed(&c.media, q.adult))
            {
                return Ok(None);
            }
            Ok(Some(AiringEpisode {
                media_id: RemoteId(a.media_id),
                episode: u32_field(a.episode, "episode")?,
                airing_at: non_negative(a.airing_at, "airing time")?,
                card,
                banner,
            }))
        });
        Ok(ResultPage {
            items,
            page: q.page.page,
            has_next,
            skipped,
        })
    }
}
