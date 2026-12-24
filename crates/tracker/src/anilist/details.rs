// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only queries for the rest of a work's page ([`crate::details`]):
//! facts, tags, related works, recommendations, the trailer, characters,
//! staff and episodes. Kept apart from [`super::queries`] so the work
//! page's reads change in one file; the schema check validates
//! [`QUERIES`] with the rest.
//!
//! Nothing social is read: no reviews, threads, activity, followers,
//! score distributions or streaming links.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Client,
    catalog::{
        SEASONS, WireCard, WirePageInfo, allowed, check_page, decode_items, from_value, image,
        parse_in,
    },
    kind_name,
};
use crate::{
    AccessToken, AdultContent, CharacterCredit, CharacterRole, Credits, EpisodeInfo, Error,
    MediaKind, PageRequest, Person, RankKind, RankScope, Ranking, RelatedWork, Relation, RemoteId,
    ResultPage, SeasonYear, SourceMaterial, StaffCredit, Studio, StudioId, Trailer, VoiceCredit,
    WorkFacts, WorkTag,
    text::{MAX_LABELS, MAX_NAME_CHARS, MAX_TITLE_CHARS, label},
};

/// The fields read for a related or recommended work: what its card
/// shows, without the airing time and genres a small cover does not use.
macro_rules! small_card_fields {
    () => {
        "id type isAdult title { romaji english native } synonyms episodes chapters volumes \
         startDate { year } format status season seasonYear \
         coverImage { extraLarge large medium color }"
    };
}

/// The facts, tags, related works, recommendations and trailer of a
/// work's page. `source(version: 3)` has the newest set of sources.
pub const FACTS: &str = concat!(
    "query MediaFacts($id: Int!, $type: MediaType!, $recSort: [RecommendationSort], ",
    "$recPerPage: Int!) { Media(id: $id, type: $type) { ",
    "id isAdult duration source(version: 3) meanScore popularity favourites ",
    "rankings { rank type allTime year season } ",
    "tags { name rank isMediaSpoiler isGeneralSpoiler isAdult } ",
    "studios { edges { isMain node { id name isAnimationStudio } } } ",
    "relations { edges { relationType(version: 2) node { ",
    small_card_fields!(),
    " } } } ",
    "trailer { id site thumbnail } ",
    "recommendations(page: 1, perPage: $recPerPage, sort: $recSort) { nodes { ",
    "mediaRecommendation { ",
    small_card_fields!(),
    " } } } } }"
);

/// One page of a work's characters, each with its first Japanese voice
/// actor.
pub const CHARACTERS: &str = concat!(
    "query Characters($id: Int!, $type: MediaType!, $page: Int!, $perPage: Int!, ",
    "$sort: [CharacterSort], $voiceSort: [StaffSort]) { Media(id: $id, type: $type) { ",
    "characters(page: $page, perPage: $perPage, sort: $sort) { ",
    "pageInfo { total hasNextPage } edges { role ",
    "node { id name { full native } image { large medium } } ",
    "voiceActors(language: JAPANESE, sort: $voiceSort) { ",
    "id name { full native } image { large medium } languageV2 } } } } }"
);

/// One page of a work's staff.
pub const STAFF: &str = concat!(
    "query Staff($id: Int!, $type: MediaType!, $page: Int!, $perPage: Int!, ",
    "$sort: [StaffSort]) { Media(id: $id, type: $type) { ",
    "staff(page: $page, perPage: $perPage, sort: $sort) { ",
    "pageInfo { total hasNextPage } edges { role ",
    "node { id name { full native } image { large medium } } } } } }"
);

/// The episode titles the tracker lists for an anime. Only the titles
/// are read: not their links.
pub const EPISODE_TITLES: &str = concat!(
    "query EpisodeTitles($id: Int!) { ",
    "Media(id: $id, type: ANIME) { streamingEpisodes { title } } }"
);

/// One page of an anime's airing times, the latest episode first: a long
/// runner past the page limit still has its latest episodes.
pub const EPISODES: &str = concat!(
    "query Episodes($id: Int!, $page: Int!, $perPage: Int!, $sort: [AiringSort]) { ",
    "Page(page: $page, perPage: $perPage) { pageInfo { hasNextPage } ",
    "airingSchedules(mediaId: $id, sort: $sort) { episode airingAt } } }"
);

/// When the tracker last changed each of some works: one page of ids and
/// their `updatedAt`, to tell which pages kept on disk are out of date.
pub const VERSIONS: &str = concat!(
    "query Versions($ids: [Int], $type: MediaType, $perPage: Int!) { ",
    "Page(perPage: $perPage) { media(id_in: $ids, type: $type) { id updatedAt } } }"
);

/// Every operation of this file, with its name, for the schema check.
pub const QUERIES: [(&str, &str); 6] = [
    ("FACTS", FACTS),
    ("CHARACTERS", CHARACTERS),
    ("STAFF", STAFF),
    ("EPISODE_TITLES", EPISODE_TITLES),
    ("EPISODES", EPISODES),
    ("VERSIONS", VERSIONS),
];

/// Recommendations read for a work's page.
pub const RECOMMENDATIONS: u8 = 12;

/// Most airing pages read for one anime: its latest 500 episodes at 50
/// a page. Older ones are listed without their airing times.
pub const MAX_EPISODE_PAGES: u32 = 10;

/// Airing times per page.
const EPISODES_PER_PAGE: u8 = 50;

/// Most episodes kept for one anime.
pub const MAX_EPISODES: usize = 2000;

const SORT_RECOMMENDATIONS: &[&str] = &["RATING_DESC", "ID"];
const SORT_CHARACTERS: &[&str] = &["ROLE", "RELEVANCE", "ID"];
const SORT_STAFF: &[&str] = &["RELEVANCE", "ID"];
const SORT_EPISODES: &[&str] = &["EPISODE_DESC"];

/// The video hosts a trailer may be on, with the page that plays an id.
/// A trailer anywhere else is dropped.
const TRAILER_HOSTS: [(&str, &str); 2] = [
    ("youtube", "https://www.youtube.com/watch?v="),
    ("dailymotion", "https://www.dailymotion.com/video/"),
];

/// Longest trailer id accepted.
const MAX_TRAILER_ID: usize = 64;

/// The tracker's `MediaSource` values (version 3).
pub(crate) const SOURCES: [(&str, SourceMaterial); 15] = [
    ("ORIGINAL", SourceMaterial::Original),
    ("MANGA", SourceMaterial::Manga),
    ("LIGHT_NOVEL", SourceMaterial::LightNovel),
    ("VISUAL_NOVEL", SourceMaterial::VisualNovel),
    ("VIDEO_GAME", SourceMaterial::VideoGame),
    ("OTHER", SourceMaterial::Other),
    ("NOVEL", SourceMaterial::Novel),
    ("DOUJINSHI", SourceMaterial::Doujinshi),
    ("ANIME", SourceMaterial::Anime),
    ("WEB_NOVEL", SourceMaterial::WebNovel),
    ("LIVE_ACTION", SourceMaterial::LiveAction),
    ("GAME", SourceMaterial::Game),
    ("COMIC", SourceMaterial::Comic),
    ("MULTIMEDIA_PROJECT", SourceMaterial::MultimediaProject),
    ("PICTURE_BOOK", SourceMaterial::PictureBook),
];

/// The tracker's `MediaRelation` values.
pub(crate) const RELATIONS: [(&str, Relation); 13] = [
    ("ADAPTATION", Relation::Adaptation),
    ("PREQUEL", Relation::Prequel),
    ("SEQUEL", Relation::Sequel),
    ("PARENT", Relation::Parent),
    ("SIDE_STORY", Relation::SideStory),
    ("CHARACTER", Relation::Character),
    ("SUMMARY", Relation::Summary),
    ("ALTERNATIVE", Relation::Alternative),
    ("SPIN_OFF", Relation::SpinOff),
    ("OTHER", Relation::Other),
    ("SOURCE", Relation::Source),
    ("COMPILATION", Relation::Compilation),
    ("CONTAINS", Relation::Contains),
];

/// The tracker's `MediaRankType` values.
pub(crate) const RANK_KINDS: [(&str, RankKind); 2] =
    [("RATED", RankKind::Rated), ("POPULAR", RankKind::Popular)];

/// The tracker's `CharacterRole` values.
pub(crate) const CHARACTER_ROLES: [(&str, CharacterRole); 3] = [
    ("MAIN", CharacterRole::Main),
    ("SUPPORTING", CharacterRole::Supporting),
    ("BACKGROUND", CharacterRole::Background),
];

/// Every sort value sent, by enum, for the schema check.
#[cfg(test)]
pub(crate) const SORTS_USED: [(&str, &[&str]); 4] = [
    ("RecommendationSort", SORT_RECOMMENDATIONS),
    ("CharacterSort", SORT_CHARACTERS),
    ("StaffSort", SORT_STAFF),
    ("AiringSort", SORT_EPISODES),
];

// Wire types.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireFacts {
    is_adult: Option<bool>,
    duration: Option<i64>,
    source: Option<String>,
    mean_score: Option<i64>,
    popularity: Option<i64>,
    favourites: Option<i64>,
    rankings: Option<Vec<Value>>,
    tags: Option<Vec<Value>>,
    studios: Option<WireStudios>,
    relations: Option<WireEdges>,
    trailer: Option<WireTrailer>,
    recommendations: Option<WireRecommendations>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRank {
    rank: i64,
    #[serde(rename = "type")]
    kind: Option<String>,
    all_time: Option<bool>,
    year: Option<i64>,
    season: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTag {
    name: Option<String>,
    rank: Option<i64>,
    is_media_spoiler: Option<bool>,
    is_general_spoiler: Option<bool>,
    is_adult: Option<bool>,
}

#[derive(Deserialize)]
struct WireStudios {
    edges: Option<Vec<Option<WireStudioEdge>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireStudioEdge {
    is_main: Option<bool>,
    node: Option<WireStudio>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireStudio {
    id: Option<u64>,
    name: Option<String>,
    is_animation_studio: Option<bool>,
}

#[derive(Deserialize)]
struct WireEdges {
    edges: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRelationEdge {
    relation_type: Option<String>,
    node: Option<WireCard>,
}

#[derive(Deserialize)]
struct WireTrailer {
    id: Option<String>,
    site: Option<String>,
    thumbnail: Option<String>,
}

#[derive(Deserialize)]
struct WireRecommendations {
    nodes: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRecommendation {
    media_recommendation: Option<WireCard>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCreditPage {
    page_info: Option<WireCreditInfo>,
    edges: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCreditInfo {
    total: Option<i64>,
    has_next_page: Option<bool>,
}

#[derive(Deserialize)]
struct WireName {
    full: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct WireImage {
    large: Option<String>,
    medium: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePerson {
    id: u64,
    name: Option<WireName>,
    image: Option<WireImage>,
    language_v2: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCharacterEdge {
    role: Option<String>,
    node: Option<WirePerson>,
    voice_actors: Option<Vec<Option<WirePerson>>>,
}

#[derive(Deserialize)]
struct WireStaffEdge {
    role: Option<String>,
    node: Option<WirePerson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEpisodeTitles {
    streaming_episodes: Option<Vec<Option<WireStreamingEpisode>>>,
}

#[derive(Deserialize)]
struct WireStreamingEpisode {
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSchedule {
    page_info: Option<WirePageInfo>,
    airing_schedules: Option<Vec<Option<WireAiringNode>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PageData<T> {
    page: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAiringNode {
    episode: Option<i64>,
    airing_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MediaData<T> {
    media: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireVersion {
    id: Option<u64>,
    updated_at: Option<i64>,
}

#[derive(Deserialize)]
struct WireVersions {
    media: Option<Vec<Option<WireVersion>>>,
}

// Decoding.

fn count(v: Option<i64>) -> Option<u32> {
    v.and_then(|n| u32::try_from(n).ok())
}

fn percent(v: Option<i64>) -> Option<u8> {
    v.and_then(|n| u8::try_from(n).ok()).filter(|n| *n <= 100)
}

fn name_line(s: Option<String>) -> Option<String> {
    s.map(|s| label(&s, MAX_NAME_CHARS))
        .filter(|s| !s.is_empty())
}

fn ranking(v: Value) -> Result<Option<Ranking>, Error> {
    let r: WireRank = from_value(v)?;
    let Ok(rank) = u32::try_from(r.rank) else {
        return Ok(None);
    };
    let Some(kind) = parse_in(&RANK_KINDS, r.kind.as_deref()) else {
        return Ok(None);
    };
    let year = r.year.and_then(|y| u16::try_from(y).ok());
    let season = parse_in(&SEASONS, r.season.as_deref());
    let scope = match (r.all_time, year, season) {
        (Some(true), _, _) => RankScope::AllTime,
        (_, Some(year), Some(season)) => RankScope::Season(SeasonYear { season, year }),
        (_, Some(year), None) => RankScope::Year(year),
        _ => return Ok(None),
    };
    Ok((rank > 0).then_some(Ranking { rank, kind, scope }))
}

fn tag(v: Value, adult: AdultContent) -> Result<Option<WorkTag>, Error> {
    let t: WireTag = from_value(v)?;
    // A tag that does not say it is not adult is left out with adult
    // works, like a work would be.
    if adult == AdultContent::Exclude && t.is_adult != Some(false) {
        return Ok(None);
    }
    let Some(name) = t.name.map(|n| label(&n, MAX_NAME_CHARS)) else {
        return Ok(None);
    };
    if name.is_empty() {
        return Ok(None);
    }
    Ok(Some(WorkTag {
        name,
        percent: percent(t.rank).unwrap_or(0),
        spoiler: t.is_media_spoiler == Some(true) || t.is_general_spoiler == Some(true),
    }))
}

/// The trailer, if it is on a known host with a plain id.
fn trailer(t: WireTrailer) -> Option<Trailer> {
    let id = t.id?;
    let site = t.site?;
    let plain = !id.is_empty()
        && id.len() <= MAX_TRAILER_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain {
        return None;
    }
    let (_, base) = TRAILER_HOSTS
        .iter()
        .find(|(name, _)| site.eq_ignore_ascii_case(name))?;
    Some(Trailer {
        url: format!("{base}{id}"),
        thumbnail: image(t.thumbnail.as_deref()),
    })
}

fn person(p: WirePerson) -> Option<Person> {
    let (full, native) = p.name.map_or((None, None), |n| (n.full, n.native));
    let name = name_line(full)?;
    let native = name_line(native).filter(|n| *n != name);
    let image = p
        .image
        .and_then(|i| image(i.medium.as_deref()).or_else(|| image(i.large.as_deref())));
    Some(Person {
        id: p.id,
        name,
        native,
        image,
    })
}

fn credits<T>(
    page: Option<WireCreditPage>,
    at: PageRequest,
    f: impl FnMut(Value) -> Result<Option<T>, Error>,
) -> Credits<T> {
    let Some(p) = page else {
        return Credits {
            page: ResultPage::empty(at.page),
            total: Some(0),
        };
    };
    let info = p.page_info;
    let (items, skipped) = decode_items(p.edges, f);
    Credits {
        page: ResultPage {
            items,
            page: at.page,
            has_next: info.as_ref().and_then(|i| i.has_next_page).unwrap_or(false),
            skipped,
        },
        total: info.and_then(|i| count(i.total)),
    }
}

/// The number and title of a listed episode written as "Episode 3 -
/// Title"; `None` for any other shape, whose number is not known.
fn listed_title(raw: &str) -> Option<(u32, String)> {
    let rest = raw.trim().strip_prefix("Episode ")?;
    let (n, title) = rest.split_once(" - ")?;
    let n: u32 = n.trim().parse().ok()?;
    let title = label(title, MAX_TITLE_CHARS);
    (n > 0 && !title.is_empty()).then_some((n, title))
}

impl Client {
    pub(super) fn read_facts(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<WorkFacts, Error> {
        let d: MediaData<Value> = self.run(
            FACTS,
            &json!({
                "id": id.0,
                "type": kind_name(kind),
                "recSort": SORT_RECOMMENDATIONS,
                "recPerPage": RECOMMENDATIONS,
            }),
            token,
        )?;
        let v = d.media.filter(|v| !v.is_null()).ok_or(Error::NotFound)?;
        let f: WireFacts = from_value(v)?;
        if adult == AdultContent::Exclude && f.is_adult != Some(false) {
            return Err(Error::AdultHidden);
        }
        let (mut rankings, _) = decode_items(f.rankings, ranking);
        rankings.sort_by_key(|r| r.rank);
        rankings.dedup();
        let (mut tags, _) = decode_items(f.tags, |v| tag(v, adult));
        tags.sort_by_key(|t| std::cmp::Reverse(t.percent));
        tags.truncate(MAX_LABELS);
        let mut studios = Vec::new();
        let mut producers = Vec::new();
        let edges = f.studios.and_then(|s| s.edges).unwrap_or_default();
        for e in edges.into_iter().flatten() {
            let Some(node) = e.node else { continue };
            let (Some(id), Some(name)) = (node.id, name_line(node.name)) else {
                continue;
            };
            let list = if node.is_animation_studio == Some(true) && e.is_main != Some(false) {
                &mut studios
            } else {
                &mut producers
            };
            let studio = Studio {
                id: StudioId(id),
                name,
            };
            if !list.contains(&studio) && list.len() < MAX_LABELS {
                list.push(studio);
            }
        }
        let other = kind;
        let (related, _) = decode_items(f.relations.and_then(|r| r.edges), |v| {
            let e: WireRelationEdge = from_value(v)?;
            let Some(node) = e.node else { return Ok(None) };
            let card = node.into_card(other)?;
            let relation =
                parse_in(&RELATIONS, e.relation_type.as_deref()).unwrap_or(Relation::Other);
            Ok(allowed(&card.media, adult).then_some(RelatedWork { relation, card }))
        });
        let (recommendations, _) = decode_items(f.recommendations.and_then(|r| r.nodes), |v| {
            let r: WireRecommendation = from_value(v)?;
            let Some(node) = r.media_recommendation else {
                return Ok(None);
            };
            let card = node.into_card(kind)?;
            Ok((allowed(&card.media, adult) && card.media.id != id).then_some(card))
        });
        Ok(WorkFacts {
            duration: count(f.duration).filter(|d| *d > 0),
            source: parse_in(&SOURCES, f.source.as_deref()),
            mean_score: percent(f.mean_score),
            popularity: count(f.popularity),
            favourites: count(f.favourites),
            studios,
            producers,
            rankings,
            tags,
            related,
            recommendations,
            trailer: f.trailer.and_then(trailer),
        })
    }

    pub(super) fn read_characters(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: PageRequest,
    ) -> Result<Credits<CharacterCredit>, Error> {
        #[derive(Deserialize)]
        struct M {
            characters: Option<WireCreditPage>,
        }
        check_page(page)?;
        let d: MediaData<M> = self.run(
            CHARACTERS,
            &json!({
                "id": id.0, "type": kind_name(kind),
                "page": page.page, "perPage": page.per_page,
                "sort": SORT_CHARACTERS, "voiceSort": SORT_STAFF,
            }),
            token,
        )?;
        let m = d.media.ok_or(Error::NotFound)?;
        Ok(credits(m.characters, page, |v| {
            let e: WireCharacterEdge = from_value(v)?;
            let Some(character) = e.node.and_then(person) else {
                return Ok(None);
            };
            let voice = e
                .voice_actors
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .find_map(|p| {
                    let language = name_line(p.language_v2.clone());
                    person(p).map(|actor| VoiceCredit { actor, language })
                });
            Ok(Some(CharacterCredit {
                character,
                role: parse_in(&CHARACTER_ROLES, e.role.as_deref()),
                voice,
            }))
        }))
    }

    pub(super) fn read_staff(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: PageRequest,
    ) -> Result<Credits<StaffCredit>, Error> {
        #[derive(Deserialize)]
        struct M {
            staff: Option<WireCreditPage>,
        }
        check_page(page)?;
        let d: MediaData<M> = self.run(
            STAFF,
            &json!({
                "id": id.0, "type": kind_name(kind),
                "page": page.page, "perPage": page.per_page,
                "sort": SORT_STAFF,
            }),
            token,
        )?;
        let m = d.media.ok_or(Error::NotFound)?;
        Ok(credits(m.staff, page, |v| {
            let e: WireStaffEdge = from_value(v)?;
            let Some(person) = e.node.and_then(person) else {
                return Ok(None);
            };
            Ok(Some(StaffCredit {
                person,
                role: name_line(e.role),
            }))
        }))
    }

    pub(super) fn read_versions(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        ids: &[RemoteId],
    ) -> Result<Vec<(RemoteId, u64)>, Error> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if ids.len() > usize::from(crate::MAX_VERSION_IDS) {
            return Err(Error::Invalid("too many works at once"));
        }
        let ids: Vec<u64> = ids.iter().map(|id| id.0).collect();
        let d: PageData<WireVersions> = self.run(
            VERSIONS,
            &json!({
                "ids": ids,
                "type": kind_name(kind),
                "perPage": crate::MAX_VERSION_IDS,
            }),
            token,
        )?;
        Ok(d.page
            .and_then(|p| p.media)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let at = u64::try_from(v.updated_at?).ok()?;
                Some((RemoteId(v.id?), at))
            })
            .filter(|(id, _)| ids.contains(&id.0))
            .collect())
    }

    pub(super) fn read_episodes(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
    ) -> Result<Vec<EpisodeInfo>, Error> {
        let mut by_number: std::collections::BTreeMap<u32, EpisodeInfo> =
            std::collections::BTreeMap::new();
        let titles: MediaData<WireEpisodeTitles> =
            self.run(EPISODE_TITLES, &json!({ "id": id.0 }), token)?;
        let listed = titles
            .media
            .ok_or(Error::NotFound)?
            .streaming_episodes
            .unwrap_or_default();
        for (n, title) in listed
            .into_iter()
            .flatten()
            .filter_map(|e| e.title.as_deref().and_then(listed_title))
        {
            by_number
                .entry(n)
                .or_insert(EpisodeInfo {
                    number: n,
                    title: None,
                    airing_at: None,
                })
                .title
                .get_or_insert(title);
        }
        let mut page = 1;
        loop {
            let d: PageData<WireSchedule> = self.run(
                EPISODES,
                &json!({
                    "id": id.0,
                    "page": page,
                    "perPage": EPISODES_PER_PAGE,
                    "sort": SORT_EPISODES,
                }),
                token,
            )?;
            let schedule = d.page;
            let has_next = schedule
                .as_ref()
                .and_then(|s| s.page_info.as_ref())
                .and_then(|p| p.has_next_page)
                .unwrap_or(false);
            let nodes = schedule
                .and_then(|s| s.airing_schedules)
                .unwrap_or_default();
            for node in nodes.into_iter().flatten() {
                let (Some(Ok(n)), Some(Ok(at))) = (
                    node.episode.map(u32::try_from),
                    node.airing_at.map(u64::try_from),
                ) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                by_number
                    .entry(n)
                    .or_insert(EpisodeInfo {
                        number: n,
                        title: None,
                        airing_at: None,
                    })
                    .airing_at = Some(at);
            }
            if !has_next || page >= MAX_EPISODE_PAGES || by_number.len() >= MAX_EPISODES {
                break;
            }
            page += 1;
        }
        // The latest ones, if there are more than that.
        let older = by_number.len().saturating_sub(MAX_EPISODES);
        Ok(by_number.into_values().skip(older).collect())
    }
}

/// Where the enums the work page reads differ from the adapter's tables,
/// and the sort values it sends that the schema lacks.
#[cfg(test)]
pub(super) fn enum_drift(schema: &super::schema_check::Schema) -> Vec<String> {
    use std::collections::BTreeSet;
    fn names<T>(t: &[(&str, T)]) -> BTreeSet<String> {
        t.iter().map(|(n, _)| (*n).to_owned()).collect()
    }
    let mut out = Vec::new();
    for (ty, ours) in [
        ("MediaSource", names(&SOURCES)),
        ("MediaRelation", names(&RELATIONS)),
        ("MediaRankType", names(&RANK_KINDS)),
        ("CharacterRole", names(&CHARACTER_ROLES)),
    ] {
        let have = schema.enum_values(ty);
        if have != ours {
            out.push(format!("{ty} is now {have:?}"));
        }
    }
    for (ty, used) in SORTS_USED {
        let have = schema.enum_values(ty);
        for v in used {
            if !have.contains(*v) {
                out.push(format!("{ty} has no {v}"));
            }
        }
    }
    if !schema.enum_values("StaffLanguage").contains("JAPANESE") {
        out.push("StaffLanguage has no JAPANESE".into());
    }
    out
}
