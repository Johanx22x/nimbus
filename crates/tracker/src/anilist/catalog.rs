// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only catalogue queries: a work's page, search, Discover lists,
//! genres and the airing schedule. Schema facts behind them are in
//! `docs/spikes/s4.md`, "Catalogue reads".

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Client, MAX_SEARCH_LEN, WireEntry, WireFuzzyDate, WireMedia, kind_name, queries};
use crate::{
    AccessToken, AdultContent, AiringEpisode, AiringQuery, AiringScope, BrowseQuery, CoverImages,
    DiscoverList, Error, Genre, ImageUrl, Media, MediaCard, MediaDetails, MediaFormat, MediaKind,
    NextAiring, PageRequest, ReleaseStatus, RemoteId, ResultPage, Rgb, SearchQuery, Season,
    TimeRange,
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
const SORT_AIRING: &[&str] = &["TIME", "ID"];

/// Every `MediaSort` value sent, for the schema check.
#[cfg(test)]
pub(crate) const MEDIA_SORTS_USED: [&[&str]; 4] =
    [SORT_SEARCH, SORT_TRENDING, SORT_POPULAR, SORT_TOP];
/// Every `AiringSort` value sent, for the schema check.
#[cfg(test)]
pub(crate) const AIRING_SORTS_USED: &[&str] = SORT_AIRING;

fn name_of<T: PartialEq + Copy>(table: &[(&'static str, T)], v: T) -> &'static str {
    table.iter().find(|(_, t)| *t == v).map_or("", |(n, _)| n)
}

/// `None` for a value this adapter does not know yet (the schema check
/// reports new ones), so a new value never breaks a whole response.
fn parse_in<T: Copy>(table: &[(&str, T)], s: Option<&str>) -> Option<T> {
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
struct WireCard {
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
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePageInfo {
    has_next_page: Option<bool>,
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
fn allowed(media: &Media, adult: AdultContent) -> bool {
    adult == AdultContent::Include || media.is_adult == Some(false)
}

impl WireCard {
    fn into_card(self, expected: MediaKind) -> Result<MediaCard, Error> {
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
fn decode_items<T>(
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

fn from_value<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, Error> {
    serde_json::from_value(v).map_err(|e| Error::Decode(clean(&e.to_string())))
}

fn check_page(p: PageRequest) -> Result<(), Error> {
    if p.page == 0 || i32::try_from(p.page).is_err() {
        return Err(Error::Invalid("page numbers start at 1"));
    }
    if p.per_page == 0 || p.per_page > MAX_PER_PAGE {
        return Err(Error::Invalid("page size out of range"));
    }
    Ok(())
}

fn page_vars(p: PageRequest, kind: MediaKind) -> Map<String, Value> {
    let mut vars = Map::new();
    vars.insert("page".into(), json!(p.page));
    vars.insert("perPage".into(), json!(p.per_page));
    vars.insert("type".into(), json!(kind_name(kind)));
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
        })
    }

    pub(super) fn read_search_page(
        &self,
        token: Option<&AccessToken>,
        q: &SearchQuery,
    ) -> Result<ResultPage<MediaCard>, Error> {
        check_page(q.page)?;
        let text = q.text.trim();
        if text.is_empty() {
            return Err(Error::Invalid("empty search"));
        }
        if text.chars().count() > MAX_SEARCH_LEN {
            return Err(Error::Invalid("search text too long"));
        }
        let mut vars = page_vars(q.page, q.kind);
        vars.insert("search".into(), json!(text));
        sort_var(&mut vars, SORT_SEARCH);
        adult_var(&mut vars, q.adult);
        self.media_page(token, q.kind, q.page, q.adult, vars)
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
        match q.list {
            DiscoverList::Trending => sort_var(&mut vars, SORT_TRENDING),
            DiscoverList::PopularInSeason(sy) => {
                if f.season.is_some() || f.year.is_some() {
                    return Err(Error::Invalid("the seasonal list sets its own season"));
                }
                season = Some((sy.season, Some(sy.year)));
                sort_var(&mut vars, SORT_POPULAR);
            }
            DiscoverList::Upcoming => {
                vars.insert("status".into(), json!("NOT_YET_RELEASED"));
                sort_var(&mut vars, SORT_POPULAR);
            }
            DiscoverList::AllTimeTop => sort_var(&mut vars, SORT_TOP),
        }
        if let Some(format) = f.format {
            if format.kind() != q.kind {
                return Err(Error::Invalid("the format belongs to the other kind"));
            }
            vars.insert("format".into(), json!(name_of(&FORMATS, format)));
        }
        if let Some(genre) = &f.genre {
            if genre.trim().is_empty()
                || genre.chars().count() > MAX_GENRE_LEN
                || genre.chars().any(char::is_control)
            {
                return Err(Error::Invalid("bad genre name"));
            }
            vars.insert("genre".into(), json!(genre));
        }
        if let Some(y) = f.year.or(season.and_then(|(_, y)| y))
            && !(1..=9999).contains(&y)
        {
            return Err(Error::Invalid("year out of range"));
        }
        match season {
            Some((_, None)) => return Err(Error::Invalid("a season needs a year")),
            Some(_) if q.kind == MediaKind::Manga => {
                return Err(Error::Invalid("seasons are for anime"));
            }
            // The season's year, which may start the December before.
            Some((s, Some(y))) => {
                vars.insert("season".into(), json!(name_of(&SEASONS, s)));
                vars.insert("seasonYear".into(), json!(y));
            }
            // Started in the year: dates are YYYYMMDD with unknown parts
            // as zero, and both bounds are exclusive.
            None => {
                if let Some(y) = f.year {
                    let y = u32::from(y);
                    vars.insert("startAfter".into(), json!(y * 10_000 - 1));
                    vars.insert("startBefore".into(), json!(y * 10_000 + 9_999));
                }
            }
        }
        adult_var(&mut vars, q.adult);
        self.media_page(token, q.kind, q.page, q.adult, vars)
    }

    fn media_page(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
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
            let card = from_value::<WireCard>(v)?.into_card(kind)?;
            Ok(allowed(&card.media, adult).then_some(card))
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
            // A name that is not one the tracker could filter by as sent
            // is left out, not changed: a filter needs the exact name.
            .filter(|g| !g.chars().any(char::is_control))
            .map(|g| label(&g, MAX_GENRE_CHARS + 1))
            .filter(|g| !g.is_empty() && g.chars().count() <= MAX_GENRE_LEN)
            .filter(|g| seen.insert(g.clone()))
            .take(MAX_GENRES)
            .map(|name| Genre {
                adult_only: ADULT_ONLY_GENRES
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&name)),
                name,
            })
            .collect())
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
