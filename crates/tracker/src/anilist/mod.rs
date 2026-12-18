// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `AniList` adapter: the only module that knows this tracker.
//!
//! - Login: OAuth implicit grant (no client secret); the token comes in
//!   the redirect's fragment, or is copied from the PIN page.
//!   <https://docs.anilist.co/guide/auth/implicit>
//! - API: GraphQL over HTTPS POST, with the hand-written queries in
//!   [`queries`] and serde; no schema is committed (ADR 0006). A scheduled
//!   workflow checks the queries against the live schema.
//! - Errors: a missing token is HTTP 401; an invalid or expired one is
//!   HTTP 400 "Invalid token" (measured in spike S4). Both are
//!   [`Error::Unauthorized`]. HTTP 403 means the API is switched off.
//! - Rate limit: 90 requests per minute documented, 30 while the API runs
//!   degraded; the client follows `X-RateLimit-*` and `Retry-After`.
//!   <https://docs.anilist.co/guide/rate-limiting>

pub mod queries;
#[cfg(test)]
mod schema_check;

use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use crate::{
    AccessToken, Capabilities, EntryId, EntryUpdate, Error, ListEntry, ListStatus, LoginFlow,
    Media, MediaKind, Progress, RemoteId, Score, Title, Tracker, UserId, Viewer,
    error::clean,
    http::{self, Http},
    valid_list_name,
};

/// [`Tracker::id`] of this adapter.
pub const ID: &str = "anilist";
/// The tracker's name, for the UI.
pub const DISPLAY_NAME: &str = "AniList";
/// Where the browser goes to log in.
pub const AUTHORIZE_URL: &str = "https://anilist.co/api/v2/oauth/authorize";
/// The redirect URL to register for the copy-and-paste (PIN) client.
pub const PIN_REDIRECT: &str = "https://anilist.co/api/v2/oauth/pin";
/// The GraphQL endpoint.
pub const GRAPHQL_URL: &str = "https://graphql.anilist.co";
/// Environment variables that set the client ids, for development and
/// forks (ADR 0006). The release build will carry its own default.
pub const ENV_CLIENT_ID: &str = "TENO_ANILIST_CLIENT_ID";
/// See [`ENV_CLIENT_ID`]; the client whose redirect is [`PIN_REDIRECT`].
pub const ENV_PIN_CLIENT_ID: &str = "TENO_ANILIST_PIN_CLIENT_ID";
/// The limiter starts at the degraded limit; the server's header raises it.
const INITIAL_LIMIT_PER_MIN: u32 = 30;
/// Results of one search.
pub const SEARCH_RESULTS: u8 = 10;
/// Longest search text sent, in characters.
pub const MAX_SEARCH_LEN: usize = 200;

/// A registered client's id: digits only, so it cannot smuggle parameters
/// into the authorize URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientId(String);

impl ClientId {
    /// `None` unless `id` is 1 to 32 ASCII digits.
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        let id = id.trim();
        (!id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self(id.to_owned()))
    }
}

/// The two registered clients (ADR 0006): one redirects to the app's URI
/// scheme, the other to the PIN page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientIds {
    /// Client for [`LoginFlow::Redirect`].
    pub redirect: Option<ClientId>,
    /// Client for [`LoginFlow::Pin`].
    pub pin: Option<ClientId>,
}

impl ClientIds {
    /// Reads [`ENV_CLIENT_ID`] and [`ENV_PIN_CLIENT_ID`]; invalid values
    /// are ignored.
    #[must_use]
    pub fn from_env() -> Self {
        let read = |name| {
            std::env::var(name)
                .ok()
                .as_deref()
                .and_then(ClientId::parse)
        };
        Self {
            redirect: read(ENV_CLIENT_ID),
            pin: read(ENV_PIN_CLIENT_ID),
        }
    }
}

/// The authorize URL for the implicit grant. The redirect URL is not a
/// parameter: it is whatever is registered for the client.
#[must_use]
pub fn authorize_url(client: &ClientId, state: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client.0)
        .append_pair("response_type", "token")
        .append_pair("state", state)
        .finish();
    format!("{AUTHORIZE_URL}?{query}")
}

/// The adapter.
pub struct Client {
    http: Http,
    clients: ClientIds,
}

impl Client {
    /// A client for the live API.
    #[must_use]
    pub fn new(clients: ClientIds) -> Self {
        Self {
            http: Http::new(
                GRAPHQL_URL,
                INITIAL_LIMIT_PER_MIN,
                http::Settings::default(),
            ),
            clients,
        }
    }

    #[cfg(test)]
    fn with_http(http: Http) -> Self {
        Self {
            http,
            clients: ClientIds::default(),
        }
    }

    /// Runs one operation and decodes its `data`.
    fn run<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: &Value,
        token: Option<&AccessToken>,
    ) -> Result<T, Error> {
        let body = json!({ "query": query, "variables": variables });
        let r = self.http.post_json(&body, token)?;
        decode(r.status, r.body)
    }
}

#[derive(Debug, Deserialize)]
struct GqlError {
    #[serde(default)]
    message: String,
    status: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct GqlResponse {
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

/// Turns a response into a result. Errors and status are judged before the
/// typed data is decoded, so an error body (`"Viewer": null`, or HTML from
/// a proxy) is reported as what it is, not as a decode failure.
fn decode<T: DeserializeOwned>(status: u16, body: Result<Value, String>) -> Result<T, Error> {
    let body = match body {
        Ok(v) => v,
        Err(why) => {
            return Err(match status {
                200..=299 => Error::Decode(clean(&why)),
                401 => Error::Unauthorized,
                403 => Error::Unavailable("HTTP 403".into()),
                404 => Error::NotFound,
                s => Error::Server {
                    status: s,
                    message: "the body is not JSON".into(),
                },
            });
        }
    };
    let r: GqlResponse = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) if (200..300).contains(&status) => return Err(Error::Decode(clean(&e.to_string()))),
        Err(_) => {
            return Err(Error::Server {
                status,
                message: "no GraphQL response".into(),
            });
        }
    };
    let data = classify(status, r)?;
    serde_json::from_value(data).map_err(|e| Error::Decode(clean(&e.to_string())))
}

fn classify(status: u16, r: GqlResponse) -> Result<Value, Error> {
    // Measured on 2026-12-17: no token on Viewer gives HTTP 401
    // "Unauthorized."; a malformed or unknown token gives HTTP 400
    // "Invalid token". Both mean the session is gone.
    let unauthorized = status == 401
        || r.errors.iter().any(|e| {
            e.status == Some(401) || e.message.trim().eq_ignore_ascii_case("invalid token")
        });
    if unauthorized {
        return Err(Error::Unauthorized);
    }
    if let Some(e) = r.errors.first() {
        let s = e.status.unwrap_or(status);
        return Err(match s {
            403 => Error::Unavailable(clean(&e.message)),
            404 => Error::NotFound,
            429 => Error::RateLimited { retry_in: None },
            _ => Error::Server {
                status: s,
                message: clean(&e.message),
            },
        });
    }
    if !(200..300).contains(&status) {
        return Err(Error::Server {
            status,
            message: "no error message".into(),
        });
    }
    match r.data {
        Some(Value::Null) | None => Err(Error::Decode("no data and no errors".into())),
        Some(d) => Ok(d),
    }
}

fn kind_name(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Anime => "ANIME",
        MediaKind::Manga => "MANGA",
    }
}

fn status_name(s: ListStatus) -> &'static str {
    match s {
        ListStatus::Current => "CURRENT",
        ListStatus::Planning => "PLANNING",
        ListStatus::Completed => "COMPLETED",
        ListStatus::Dropped => "DROPPED",
        ListStatus::Paused => "PAUSED",
        ListStatus::Repeating => "REPEATING",
    }
}

/// Every value of the tracker's list status enum this adapter knows.
#[cfg(test)]
pub(crate) const STATUS_NAMES: [&str; 6] = [
    "CURRENT",
    "PLANNING",
    "COMPLETED",
    "DROPPED",
    "PAUSED",
    "REPEATING",
];

fn parse_status(s: &str) -> Result<ListStatus, Error> {
    Ok(match s {
        "CURRENT" => ListStatus::Current,
        "PLANNING" => ListStatus::Planning,
        "COMPLETED" => ListStatus::Completed,
        "DROPPED" => ListStatus::Dropped,
        "PAUSED" => ListStatus::Paused,
        "REPEATING" => ListStatus::Repeating,
        _ => return Err(Error::Decode(format!("unknown list status {}", clean(s)))),
    })
}

// Wire types. Unknown fields are ignored; every field the tracker may
// leave null is optional.

#[derive(Deserialize)]
struct WireViewer {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct WireTitle {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct WireDate {
    year: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireMedia {
    id: u64,
    #[serde(rename = "type")]
    kind: Option<String>,
    is_adult: Option<bool>,
    title: Option<WireTitle>,
    #[serde(default)]
    synonyms: Option<Vec<Option<String>>>,
    episodes: Option<u32>,
    chapters: Option<u32>,
    volumes: Option<u32>,
    start_date: Option<WireDate>,
}

impl WireMedia {
    fn into_media(self, expected: MediaKind) -> Result<Media, Error> {
        let kind = match self.kind.as_deref() {
            Some("ANIME") => MediaKind::Anime,
            Some("MANGA") => MediaKind::Manga,
            None => expected,
            Some(other) => {
                return Err(Error::Decode(format!(
                    "unknown media type {}",
                    clean(other)
                )));
            }
        };
        let title = self.title.map_or_else(Title::default, |t| Title {
            romaji: t.romaji,
            english: t.english,
            native: t.native,
        });
        Ok(Media {
            id: RemoteId(self.id),
            kind,
            title,
            synonyms: self
                .synonyms
                .unwrap_or_default()
                .into_iter()
                .flatten()
                .collect(),
            episodes: self.episodes,
            chapters: self.chapters,
            volumes: self.volumes,
            start_year: self
                .start_date
                .and_then(|d| d.year)
                .and_then(|y| u16::try_from(y).ok()),
            is_adult: self.is_adult.unwrap_or(false),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEntry {
    id: Option<u64>,
    status: Option<String>,
    progress: Option<u32>,
    progress_volumes: Option<u32>,
    score: Option<f64>,
    updated_at: Option<i64>,
    hidden_from_status_lists: Option<bool>,
    /// A map from list name to "is in it" (the documented default shape);
    /// the array shape (`asArray`) is read too.
    custom_lists: Option<Value>,
    media: Option<WireMedia>,
}

/// The names of the custom lists an entry is in.
fn enabled_lists(v: Option<Value>) -> Vec<String> {
    let mut names: Vec<String> = match v {
        Some(Value::Object(map)) => map
            .into_iter()
            .filter(|(_, on)| on.as_bool() == Some(true))
            .map(|(name, _)| name)
            .collect(),
        Some(Value::Array(items)) => items
            .into_iter()
            .filter(|i| i["enabled"].as_bool() == Some(true))
            .filter_map(|i| i["name"].as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    names.sort();
    names
}

impl WireEntry {
    /// `None` for an entry without its media (deleted on the tracker).
    fn into_entry(self, kind: MediaKind) -> Result<Option<ListEntry>, Error> {
        let Some(media) = self.media else {
            return Ok(None);
        };
        let media = media.into_media(kind)?;
        let status = parse_status(
            self.status
                .as_deref()
                .ok_or_else(|| Error::Decode("list entry without a status".into()))?,
        )?;
        let volumes = match media.kind {
            MediaKind::Anime => 0,
            MediaKind::Manga => self.progress_volumes.unwrap_or(0),
        };
        Ok(Some(ListEntry {
            entry_id: self.id.map(EntryId),
            media,
            status,
            progress: Progress {
                count: self.progress.unwrap_or(0),
                volumes,
            },
            score: self.score.and_then(score),
            updated_at: self
                .updated_at
                .and_then(|s| u64::try_from(s).ok())
                .filter(|s| *s > 0)
                .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s))),
            custom_lists: enabled_lists(self.custom_lists),
            hidden_from_status_lists: self.hidden_from_status_lists.unwrap_or(false),
        }))
    }
}

/// The 100-point score, rounded; 0 means "not scored".
fn score(points: f64) -> Option<Score> {
    if !(0.5..=100.0).contains(&points) {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the range is checked first"
    )]
    Score::new(points.round() as u8)
}

impl Tracker for Client {
    fn id(&self) -> &'static str {
        ID
    }

    fn display_name(&self) -> &'static str {
        DISPLAY_NAME
    }

    fn authorize_url(&self, flow: LoginFlow, state: &str) -> Option<String> {
        let client = match flow {
            LoginFlow::Redirect => self.clients.redirect.as_ref(),
            LoginFlow::Pin => self.clients.pin.as_ref(),
        }?;
        Some(authorize_url(client, state))
    }

    fn viewer(&self, token: &AccessToken) -> Result<Viewer, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            viewer: Option<WireViewer>,
        }
        let d: Data = self.run(queries::VIEWER, &json!({}), Some(token))?;
        let v = d.viewer.ok_or(Error::Unauthorized)?;
        Ok(Viewer {
            id: UserId(v.id),
            name: v.name,
        })
    }

    fn list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
    ) -> Result<Vec<ListEntry>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media_list_collection: Option<Collection>,
        }
        #[derive(Deserialize)]
        struct Collection {
            #[serde(default)]
            lists: Option<Vec<Option<Group>>>,
        }
        #[derive(Deserialize)]
        struct Group {
            #[serde(default)]
            entries: Option<Vec<Option<WireEntry>>>,
        }
        let d: Data = self.run(
            queries::LIST,
            &json!({ "userId": user.0, "type": kind_name(kind) }),
            Some(token),
        )?;
        let groups = d
            .media_list_collection
            .and_then(|c| c.lists)
            .unwrap_or_default();
        let mut out: Vec<ListEntry> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // Every group, custom lists included: an entry hidden from the
        // status lists is only in its custom lists. An entry in several
        // groups is the same entry, kept once.
        for g in groups.into_iter().flatten() {
            for e in g.entries.unwrap_or_default().into_iter().flatten() {
                if let Some(entry) = e.into_entry(kind)?
                    && seen.insert(entry.media.id)
                {
                    out.push(entry);
                }
            }
        }
        Ok(out)
    }

    fn media(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
    ) -> Result<Media, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media: Option<WireMedia>,
        }
        let d: Data = self.run(
            queries::MEDIA,
            &json!({ "id": id.0, "type": kind_name(kind) }),
            token,
        )?;
        d.media.ok_or(Error::NotFound)?.into_media(kind)
    }

    fn search(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        title: &str,
    ) -> Result<Vec<Media>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            page: Option<Page>,
        }
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            media: Option<Vec<Option<WireMedia>>>,
        }
        let title = title.trim();
        if title.is_empty() {
            return Err(Error::Invalid("empty search"));
        }
        if title.chars().count() > MAX_SEARCH_LEN {
            return Err(Error::Invalid("search text too long"));
        }
        let d: Data = self.run(
            queries::SEARCH,
            &json!({ "search": title, "type": kind_name(kind), "perPage": SEARCH_RESULTS }),
            token,
        )?;
        d.page
            .and_then(|p| p.media)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(|m| m.into_media(kind))
            .collect()
    }

    fn update_entry(&self, token: &AccessToken, update: &EntryUpdate) -> Result<ListEntry, Error> {
        if update.status.is_none() && update.progress.is_none() {
            return Err(Error::Invalid("nothing to update"));
        }
        // Variables that are not changed are left out, not sent as null.
        let mut vars = Map::new();
        vars.insert("mediaId".into(), json!(update.media.0));
        if let Some(id) = update.entry {
            vars.insert("id".into(), json!(id.0));
        }
        if let Some(s) = update.status {
            vars.insert("status".into(), json!(status_name(s)));
        }
        if let Some(p) = update.progress {
            vars.insert("progress".into(), json!(p.count));
            if update.kind == MediaKind::Manga {
                vars.insert("progressVolumes".into(), json!(p.volumes));
            }
        }
        self.save(token, update.kind, vars)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            custom_lists: true,
            remove_entries: true,
        }
    }

    fn entry(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Option<ListEntry>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media: Option<WithEntry>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WithEntry {
            media_list_entry: Option<WireEntry>,
        }
        // The token's own user: this tracker reads the entry through the
        // work, for the authenticated user.
        let _ = user;
        let d: Data = self.run(
            queries::ENTRY,
            &json!({ "mediaId": media.0, "type": kind_name(kind) }),
            Some(token),
        )?;
        match d.media.ok_or(Error::NotFound)?.media_list_entry {
            None => Ok(None),
            Some(e) => e.into_entry(kind),
        }
    }

    fn remove_entry(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<bool, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            delete_media_list_entry: Option<Deleted>,
        }
        let Some(entry) = self.entry(token, user, kind, media)? else {
            return Ok(false);
        };
        let id = entry
            .entry_id
            .ok_or_else(|| Error::Decode("the entry has no id".into()))?;
        let d: Data = self.run(queries::DELETE_ENTRY, &json!({ "id": id.0 }), Some(token))?;
        Ok(d.delete_media_list_entry
            .is_some_and(|d| d.deleted == Some(true)))
    }

    fn custom_lists(&self, token: &AccessToken, kind: MediaKind) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            viewer: Option<WireListOwner>,
        }
        let d: Data = self.run(queries::CUSTOM_LISTS, &json!({}), Some(token))?;
        Ok(d.viewer.ok_or(Error::Unauthorized)?.names(kind))
    }

    fn create_custom_list(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        name: &str,
    ) -> Result<Vec<String>, Error> {
        let name = valid_list_name(name).ok_or(Error::Invalid("not a valid list name"))?;
        // A fresh read right before the write: the write replaces the whole
        // set, so a list made on the site meanwhile must be in it.
        let mut names = self.custom_lists(token, kind)?;
        if names.iter().any(|n| n == name) {
            return Ok(names);
        }
        names.push(name.to_owned());
        let now = self.write_custom_lists(token, kind, &names)?;
        if !now.iter().any(|n| n == name) {
            return Err(Error::Decode(
                "the tracker did not keep the new list".into(),
            ));
        }
        Ok(now)
    }

    fn rename_custom_list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        from: &str,
        to: &str,
        resume: bool,
    ) -> Result<Vec<String>, Error> {
        let to = valid_list_name(to).ok_or(Error::Invalid("not a valid list name"))?;
        let from = from.trim();
        if from == to {
            return self.custom_lists(token, kind);
        }
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        // Add-then-delete would be unsafe for a change of case: if the
        // tracker compares names without case, deleting `from` could
        // delete the new list too.
        if same(from, to) {
            return Err(Error::Invalid(
                "a rename that only changes case is not supported",
            ));
        }
        // Not a rewrite of the name set: whether the tracker carries the
        // entries over to a renamed name is not documented. Instead: add
        // the new list, put every entry of the old one in it, then delete
        // the old one, whose documented effect is to remove only the list.
        // Each step is safe to repeat, so a rename that stopped resumes.
        let names = self.custom_lists(token, kind)?;
        let has_from = names.iter().any(|n| n == from);
        let has_to = names.iter().any(|n| n == to);
        let name_in_use = names.iter().any(|n| n != from && same(n, to));
        // Only an exact `to` can be the target of a resume; anything else
        // that matches it in some case is another list.
        if name_in_use && !(resume && has_to) {
            return Err(Error::Conflict("a list with that name already exists"));
        }
        if !has_from && !has_to {
            return Err(Error::NotFound);
        }
        if !has_to {
            let mut with_new = names;
            with_new.push(to.to_owned());
            let now = self.write_custom_lists(token, kind, &with_new)?;
            if !now.iter().any(|n| n == to) {
                return Err(Error::Decode(
                    "the tracker did not keep the new list".into(),
                ));
            }
        }
        if has_from {
            for e in self.list(token, user, kind)? {
                let inside = |n: &str| e.custom_lists.iter().any(|l| l == n);
                if inside(from) && !inside(to) {
                    let mut lists = e.custom_lists.clone();
                    lists.push(to.to_owned());
                    self.save_lists(token, kind, &e, &lists)?;
                }
            }
            self.delete_custom_list(token, kind, from)?;
        }
        self.custom_lists(token, kind)
    }

    fn delete_custom_list(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        name: &str,
    ) -> Result<bool, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            delete_custom_list: Option<Deleted>,
        }
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("not a valid list name"));
        }
        // A delete of one name, not a rewrite of the set: nothing made on
        // the site meanwhile can be lost.
        let d: Data = self.run(
            queries::DELETE_CUSTOM_LIST,
            &json!({ "name": name, "type": kind_name(kind) }),
            Some(token),
        )?;
        Ok(d.delete_custom_list
            .is_some_and(|d| d.deleted == Some(true)))
    }

    fn set_entry_lists(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
        lists: &[String],
    ) -> Result<ListEntry, Error> {
        let mut wanted: Vec<String> = Vec::new();
        for l in lists {
            let n = valid_list_name(l).ok_or(Error::Invalid("not a valid list name"))?;
            if !wanted.iter().any(|w| w == n) {
                wanted.push(n.to_owned());
            }
        }
        if let Some(e) = self.entry(token, user, kind, media)? {
            return self.save_lists(token, kind, &e, &wanted);
        }
        // Not in the list yet: added as planned.
        let mut vars = Map::new();
        vars.insert("mediaId".into(), json!(media.0));
        vars.insert("status".into(), json!(status_name(ListStatus::Planning)));
        vars.insert("customLists".into(), json!(wanted));
        let saved = self.save(token, kind, vars)?;
        check_lists(&saved, &wanted)?;
        Ok(saved)
    }
}

#[derive(Deserialize)]
struct Deleted {
    deleted: Option<bool>,
}

/// A user's list options, as `Viewer` and `UpdateUser` return them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireListOwner {
    media_list_options: Option<WireListOptions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireListOptions {
    anime_list: Option<WireTypeOptions>,
    manga_list: Option<WireTypeOptions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTypeOptions {
    custom_lists: Option<Vec<Option<String>>>,
}

impl WireListOwner {
    fn names(self, kind: MediaKind) -> Vec<String> {
        let of_kind = self.media_list_options.and_then(|o| match kind {
            MediaKind::Anime => o.anime_list,
            MediaKind::Manga => o.manga_list,
        });
        of_kind
            .and_then(|t| t.custom_lists)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .collect()
    }
}

/// The saved entry must be in exactly the lists asked for.
fn check_lists(saved: &ListEntry, wanted: &[String]) -> Result<(), Error> {
    let mut want = wanted.to_vec();
    want.sort();
    if saved.custom_lists == want {
        Ok(())
    } else {
        Err(Error::Decode(
            "the tracker kept a different set of lists for the entry".into(),
        ))
    }
}

impl Client {
    /// Sends `SaveMediaListEntry` with these variables.
    fn save(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        vars: Map<String, Value>,
    ) -> Result<ListEntry, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            save_media_list_entry: Option<WireEntry>,
        }
        let d: Data = self.run(queries::SAVE_ENTRY, &Value::Object(vars), Some(token))?;
        d.save_media_list_entry
            .ok_or_else(|| Error::Decode("no entry in the response".into()))?
            .into_entry(kind)?
            .ok_or_else(|| Error::Decode("the saved entry has no media".into()))
    }

    /// Sets an existing entry's custom lists, by its own id.
    fn save_lists(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        e: &ListEntry,
        lists: &[String],
    ) -> Result<ListEntry, Error> {
        let mut vars = Map::new();
        vars.insert("mediaId".into(), json!(e.media.id.0));
        if let Some(id) = e.entry_id {
            vars.insert("id".into(), json!(id.0));
        }
        vars.insert("customLists".into(), json!(lists));
        let saved = self.save(token, kind, vars)?;
        check_lists(&saved, lists)?;
        Ok(saved)
    }

    /// Replaces the set of custom list names of one kind. Callers read the
    /// set right before. Returns the names as the tracker now has them.
    fn write_custom_lists(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        names: &[String],
    ) -> Result<Vec<String>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            update_user: Option<WireListOwner>,
        }
        let key = match kind {
            MediaKind::Anime => "anime",
            MediaKind::Manga => "manga",
        };
        let mut vars = Map::new();
        vars.insert(key.into(), json!({ "customLists": names }));
        let d: Data = self.run(queries::SET_CUSTOM_LISTS, &Value::Object(vars), Some(token))?;
        Ok(d.update_user
            .ok_or_else(|| Error::Decode("no user in the response".into()))?
            .names(kind))
    }
}

#[cfg(test)]
mod tests;
