// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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

pub mod catalog;
pub mod chain;
pub mod details;
mod edit;
mod lists;
pub mod queries;
#[cfg(test)]
mod schema_check;

use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use crate::{
    AccessToken, Capabilities, EntryId, EntryUpdate, Error, ImageUrl, ListEntry, ListStatus,
    LoginFlow, Media, MediaKind, Progress, RemoteId, Score, Title, TitleLanguage, Tracker, UserId,
    Viewer,
    error::clean,
    http::{self, Http},
    text::{MAX_LABELS, MAX_NAME_CHARS, MAX_TITLE_CHARS, label},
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
/// Environment variables that set the client ids (ADR 0006). Set when
/// building, they become the build's defaults; set when running, they
/// override those, for development and forks.
pub const ENV_CLIENT_ID: &str = "NIMBUS_ANILIST_CLIENT_ID";
/// See [`ENV_CLIENT_ID`]; the client whose redirect is [`PIN_REDIRECT`].
pub const ENV_PIN_CLIENT_ID: &str = "NIMBUS_ANILIST_PIN_CLIENT_ID";
/// The names under the former product name, read for one release when
/// the new ones are unset, so a development setup keeps its login
/// through the rename (ADR 0036).
const FORMER_ENV: [(&str, &str); 2] = [
    (ENV_CLIENT_ID, "TENO_ANILIST_CLIENT_ID"), // deprecated fallback
    (ENV_PIN_CLIENT_ID, "TENO_ANILIST_PIN_CLIENT_ID"), // deprecated fallback
];
/// The client ids compiled in: [`ENV_CLIENT_ID`] and
/// [`ENV_PIN_CLIENT_ID`] as the build saw them. The release workflow sets
/// them; a build without them has no default.
const BUILT_IN: [Option<&str>; 2] = [
    option_env!("NIMBUS_ANILIST_CLIENT_ID"),
    option_env!("NIMBUS_ANILIST_PIN_CLIENT_ID"),
];

// A build with a malformed id fails here instead of shipping without a
// login. An empty value counts as unset, as `ClientId::parse` reads it.
const _: () = {
    let mut i = 0;
    while i < BUILT_IN.len() {
        if let Some(id) = BUILT_IN[i] {
            assert!(
                id.is_empty() || is_client_id(id),
                "NIMBUS_ANILIST_CLIENT_ID and NIMBUS_ANILIST_PIN_CLIENT_ID must be 1 to 32 digits"
            );
        }
        i += 1;
    }
};

/// Whether `id` is 1 to 32 ASCII digits, the form [`ClientId::parse`]
/// takes once trimmed.
const fn is_client_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            return false;
        }
        i += 1;
    }
    true
}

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
    /// are ignored. While a variable is unset, its name under the former
    /// product name is read instead, with a warning on stderr. Without a
    /// valid value at run time, the id compiled in is used.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_vars(&|name| std::env::var(name).ok(), BUILT_IN)
    }

    fn from_vars(get: &dyn Fn(&str) -> Option<String>, built_in: [Option<&str>; 2]) -> Self {
        let read = |name: &str, built_in: Option<&str>| {
            let value = get(name).or_else(|| {
                let (_, former) = FORMER_ENV.iter().find(|(new, _)| *new == name)?;
                let value = get(former)?;
                eprintln!("{former} is deprecated: set {name} instead");
                Some(value)
            });
            value
                .as_deref()
                .and_then(ClientId::parse)
                .or_else(|| built_in.and_then(ClientId::parse))
        };
        let [redirect, pin] = built_in;
        Self {
            redirect: read(ENV_CLIENT_ID, redirect),
            pin: read(ENV_PIN_CLIENT_ID, pin),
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
    /// The names of the adult tags, from the last tag read: a browse that
    /// leaves adult works out refuses them.
    adult_tags: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The season chain's reads, kept for the session.
    chain_cache: chain::Cache,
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
            adult_tags: std::sync::Mutex::default(),
            chain_cache: chain::Cache::default(),
        }
    }

    #[cfg(test)]
    fn with_http(http: Http) -> Self {
        Self {
            http,
            clients: ClientIds::default(),
            adult_tags: std::sync::Mutex::default(),
            chain_cache: chain::Cache::default(),
        }
    }

    /// Fuzzing only: every later request of this client gets `status`
    /// and `body` back, without the network.
    #[cfg(fuzzing)]
    #[doc(hidden)]
    pub fn fuzz_respond(&self, status: u16, body: &[u8]) {
        self.http.set_canned(status, body);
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
    options: Option<WireUserOptions>,
    /// Kept as any JSON value, like the title language: a profile picture
    /// of an unexpected shape reads as none, not as a failed sign-in.
    avatar: Option<Value>,
}

/// The last path segment of the picture the tracker gives an account
/// that has none of its own, in every size folder (measured 2026-12-18).
const DEFAULT_AVATAR: &str = "default.png";

/// The account's profile picture in `avatar`: the large size, else the
/// medium one, if either passes [`catalog::image`]. The tracker's generic
/// picture for an account without one is no picture, so the app's own
/// placeholder shows instead.
fn viewer_avatar(avatar: Option<&Value>) -> Option<ImageUrl> {
    let avatar = avatar?;
    ["large", "medium"].into_iter().find_map(|size| {
        catalog::image(avatar.get(size).and_then(Value::as_str))
            .filter(|url| url.path().rsplit('/').next() != Some(DEFAULT_AVATAR))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUserOptions {
    display_adult_content: Option<bool>,
    /// Kept as any JSON value, so a value added later, or one of another
    /// type, reads as unknown rather than failing the whole viewer read
    /// (and with it the sign-in).
    title_language: Option<Value>,
}

/// The account's title language enum, by name. The stylised variants
/// mean the same language with the creator's own styling, which the
/// tracker sends only when each title field is asked for with
/// `stylised: true`; the title selection does not ask for it, so they are
/// shown as the plain language. Showing the styled forms would mean a
/// second set of title fields in every media selection.
pub(crate) const TITLE_LANGUAGES: [(&str, TitleLanguage); 6] = [
    ("ROMAJI", TitleLanguage::Romaji),
    ("ENGLISH", TitleLanguage::English),
    ("NATIVE", TitleLanguage::Native),
    ("ROMAJI_STYLISED", TitleLanguage::Romaji),
    ("ENGLISH_STYLISED", TitleLanguage::English),
    ("NATIVE_STYLISED", TitleLanguage::Native),
];

/// The language `name` means; `None` for a value this adapter does not
/// know.
fn parse_title_language(name: &str) -> Option<TitleLanguage> {
    TITLE_LANGUAGES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, l)| *l)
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
        // Titles are shown as they are: made single-line and free of
        // invisible or reordering characters first.
        // Long ones are cut, so a hostile response cannot flood the UI.
        let line = |t: Option<String>| {
            t.map(|t| label(&t, MAX_TITLE_CHARS))
                .filter(|t| !t.is_empty())
        };
        let title = self.title.map_or_else(Title::default, |t| Title {
            romaji: line(t.romaji),
            english: line(t.english),
            native: line(t.native),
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
                .map(|s| label(&s, MAX_TITLE_CHARS))
                .filter(|s| !s.is_empty())
                .take(MAX_LABELS)
                .collect(),
            episodes: self.episodes,
            chapters: self.chapters,
            volumes: self.volumes,
            start_year: self
                .start_date
                .and_then(|d| d.year)
                .and_then(|y| u16::try_from(y).ok()),
            is_adult: self.is_adult,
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
    /// The score in the list owner's own format (`ownScore: score`).
    own_score: Option<f64>,
    updated_at: Option<i64>,
    hidden_from_status_lists: Option<bool>,
    /// A map from list name to "is in it" (the documented default shape);
    /// the array shape (`asArray`) is read too.
    custom_lists: Option<Value>,
    repeat: Option<u32>,
    priority: Option<u32>,
    private: Option<bool>,
    notes: Option<String>,
    advanced_scores: Option<Value>,
    started_at: Option<WireFuzzyDate>,
    completed_at: Option<WireFuzzyDate>,
    media: Option<WireEntryMedia>,
}

/// An entry's work, with its art. The art is read loosely, as JSON of any
/// shape: an image the adapter cannot use is no image, never a reason to
/// lose the entry, or the whole list.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEntryMedia {
    #[serde(flatten)]
    media: WireMedia,
    cover_image: Option<Value>,
    banner_image: Option<Value>,
}

/// The image at `v`, if it is a string that passes [`catalog::image`].
fn loose_image(v: Option<&Value>) -> Option<ImageUrl> {
    catalog::image(v?.as_str())
}

impl WireEntryMedia {
    /// The largest cover size sent that passes the checks.
    fn cover(&self) -> Option<ImageUrl> {
        let c = self.cover_image.as_ref()?;
        loose_image(c.get("extraLarge")).or_else(|| loose_image(c.get("large")))
    }

    /// The cover's colour, if it is a `#rrggbb` string.
    fn cover_color(&self) -> Option<crate::Rgb> {
        let c = self.cover_image.as_ref()?;
        crate::Rgb::parse_hex(c.get("color")?.as_str()?)
    }
}

#[derive(Deserialize)]
struct WireFuzzyDate {
    year: Option<u16>,
    month: Option<u8>,
    day: Option<u8>,
}

impl WireFuzzyDate {
    /// `None` when no part is known.
    fn into_date(self) -> Option<crate::PartialDate> {
        (self.year.is_some() || self.month.is_some() || self.day.is_some()).then_some(
            crate::PartialDate {
                year: self.year,
                month: self.month,
                day: self.day,
            },
        )
    }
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
        let Some(wire) = self.media else {
            return Ok(None);
        };
        let cover = wire.cover();
        let cover_color = wire.cover_color();
        let banner = loose_image(wire.banner_image.as_ref());
        let media = wire.media.into_media(kind)?;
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
            format_score: self.own_score.and_then(own_score),
            updated_at: self
                .updated_at
                .and_then(|s| u64::try_from(s).ok())
                .filter(|s| *s > 0)
                .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s))),
            custom_lists: enabled_lists(self.custom_lists),
            hidden_from_status_lists: self.hidden_from_status_lists.unwrap_or(false),
            details: crate::EntryDetails {
                notes: self.notes.filter(|n| !n.is_empty()),
                started: self.started_at.and_then(WireFuzzyDate::into_date),
                completed: self.completed_at.and_then(WireFuzzyDate::into_date),
                repeat: self.repeat.unwrap_or(0),
                priority: self.priority.unwrap_or(0),
                private: self.private.unwrap_or(false),
                advanced_scores: self.advanced_scores.filter(|v| !v.is_null()),
            },
            cover,
            cover_color,
            banner,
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

/// The owner-format score in tenths, rounded; 0 means "not scored".
fn own_score(value: f64) -> Option<u16> {
    if !(0.05..=100.0).contains(&value) {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the range is checked first"
    )]
    Some((value * 10.0).round() as u16)
}

/// The account's score format enum, by name.
pub(crate) const SCORE_FORMATS: [(&str, crate::ScoreFormat); 5] = [
    ("POINT_100", crate::ScoreFormat::Point100),
    ("POINT_10_DECIMAL", crate::ScoreFormat::Point10Decimal),
    ("POINT_10", crate::ScoreFormat::Point10),
    ("POINT_5", crate::ScoreFormat::Point5),
    ("POINT_3", crate::ScoreFormat::Point3),
];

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
            name: label(&v.name, MAX_NAME_CHARS),
            display_adult: v.options.as_ref().and_then(|o| o.display_adult_content),
            avatar: viewer_avatar(v.avatar.as_ref()),
            title_language: v
                .options
                .and_then(|o| o.title_language)
                .as_ref()
                .and_then(Value::as_str)
                .and_then(parse_title_language),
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

    fn media_details(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: crate::AdultContent,
    ) -> Result<crate::MediaDetails, Error> {
        self.read_details(token, kind, id, adult)
    }

    fn search_page(
        &self,
        token: Option<&AccessToken>,
        query: &crate::SearchQuery,
    ) -> Result<crate::ResultPage<crate::MediaCard>, Error> {
        self.read_search_page(token, query)
    }

    fn browse(
        &self,
        token: Option<&AccessToken>,
        query: &crate::BrowseQuery,
    ) -> Result<crate::ResultPage<crate::MediaCard>, Error> {
        self.read_browse(token, query)
    }

    fn studio_media(
        &self,
        token: Option<&AccessToken>,
        studio: crate::StudioId,
        page: crate::PageRequest,
    ) -> Result<crate::ResultPage<crate::RemoteId>, Error> {
        self.read_studio_media(token, studio, page)
    }

    fn genres(&self) -> Result<Vec<crate::Genre>, Error> {
        self.read_genres()
    }

    fn tags(&self) -> Result<Vec<crate::Tag>, Error> {
        self.read_tags()
    }

    fn airing(
        &self,
        token: Option<&AccessToken>,
        query: &crate::AiringQuery,
    ) -> Result<crate::ResultPage<crate::AiringEpisode>, Error> {
        self.read_airing(token, query)
    }

    fn media_facts(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        adult: crate::AdultContent,
    ) -> Result<crate::WorkFacts, Error> {
        self.read_facts(token, kind, id, adult)
    }

    fn characters(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: crate::PageRequest,
    ) -> Result<crate::Credits<crate::CharacterCredit>, Error> {
        self.read_characters(token, kind, id, page)
    }

    fn staff(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        id: RemoteId,
        page: crate::PageRequest,
    ) -> Result<crate::Credits<crate::StaffCredit>, Error> {
        self.read_staff(token, kind, id, page)
    }

    fn episodes(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
    ) -> Result<Vec<crate::EpisodeInfo>, Error> {
        self.read_episodes(token, id)
    }

    fn media_versions(
        &self,
        token: Option<&AccessToken>,
        kind: MediaKind,
        ids: &[RemoteId],
    ) -> Result<Vec<(RemoteId, u64)>, Error> {
        self.read_versions(token, kind, ids)
    }

    fn season_chain(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
        adult: crate::AdultContent,
    ) -> Result<crate::SeasonChain, Error> {
        self.read_season_chain(token, id, adult)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            custom_lists: true,
            remove_entries: true,
            edit_entries: true,
            favourites: true,
        }
    }

    fn image_hosts(&self) -> &'static [&'static str] {
        catalog::IMAGE_HOSTS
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
        lists::refuse_unrestorable(&entry)?;
        let id = entry
            .entry_id
            .ok_or_else(|| Error::Decode("the entry has no id".into()))?;
        let d: Data = self.run(queries::DELETE_ENTRY, &json!({ "id": id.0 }), Some(token))?;
        Ok(d.delete_media_list_entry
            .is_some_and(|d| d.deleted == Some(true)))
    }

    fn custom_lists(&self, token: &AccessToken, kind: MediaKind) -> Result<Vec<String>, Error> {
        Ok(lists::names(&self.read_options(token)?, kind))
    }

    fn list_options(&self, token: &AccessToken) -> Result<crate::ListOptions, Error> {
        let opts = self.read_options(token)?;
        let score_format = opts["scoreFormat"].as_str().and_then(|name| {
            SCORE_FORMATS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, f)| *f)
        });
        Ok(crate::ListOptions {
            score_format,
            custom_lists: [MediaKind::Anime, MediaKind::Manga]
                .into_iter()
                .map(|k| (k, lists::names(&opts, k)))
                .collect(),
        })
    }

    fn save_entry(
        &self,
        token: &AccessToken,
        write: &crate::EntryWrite,
    ) -> Result<ListEntry, Error> {
        let vars = edit::save_vars(write)?;
        self.save(token, write.kind, vars)
    }

    fn favourite(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<crate::Favourite, Error> {
        self.read_favourite(token, kind, media)
    }

    fn set_favourite(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
        on: bool,
    ) -> Result<crate::Favourite, Error> {
        self.write_favourite(token, kind, media, on)
    }

    fn create_custom_list(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        name: &str,
    ) -> Result<Vec<String>, Error> {
        let p = self.plan_create(token, kind, name)?;
        self.run_create(token, kind, &p)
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
        match self.plan_rename(token, user, kind, from, to, resume)? {
            None => self.custom_lists(token, kind),
            Some(p) => self.run_rename(token, user, kind, &p),
        }
    }

    fn delete_custom_list(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        name: &str,
    ) -> Result<bool, Error> {
        match self.plan_delete(token, user, kind, name)? {
            None => Ok(false),
            Some(p) => self.run_delete(token, user, kind, &p),
        }
    }

    fn set_entry_lists(
        &self,
        token: &AccessToken,
        user: UserId,
        kind: MediaKind,
        media: RemoteId,
        lists: &[String],
    ) -> Result<ListEntry, Error> {
        let p = self.plan_set_lists(token, user, kind, media, lists)?;
        self.run_set_lists(token, kind, &p)
    }

    fn list_settings(&self, token: &AccessToken) -> Result<Value, Error> {
        self.read_options(token)
    }

    fn dry_run(
        &self,
        token: &AccessToken,
        user: UserId,
        op: &crate::ListOp,
    ) -> Result<Vec<crate::PlannedMutation>, Error> {
        self.plan_op(token, user, op)
    }
}

#[derive(Deserialize)]
struct Deleted {
    deleted: Option<bool>,
}

impl Client {
    /// Sends `SaveMediaListEntry` with these variables.
    fn save(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        vars: Map<String, Value>,
    ) -> Result<ListEntry, Error> {
        let data: Value = self.run(queries::SAVE_ENTRY, &Value::Object(vars), Some(token))?;
        saved_entry(kind, data)
    }
}

/// The entry in a `SaveMediaListEntry` response.
fn saved_entry(kind: MediaKind, data: Value) -> Result<ListEntry, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Data {
        save_media_list_entry: Option<WireEntry>,
    }
    let d: Data = serde_json::from_value(data).map_err(|e| Error::Decode(clean(&e.to_string())))?;
    d.save_media_list_entry
        .ok_or_else(|| Error::Decode("no entry in the response".into()))?
        .into_entry(kind)?
        .ok_or_else(|| Error::Decode("the saved entry has no media".into()))
}

#[cfg(test)]
mod catalog_tests;
#[cfg(test)]
mod chain_tests;
#[cfg(test)]
mod details_tests;
#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod tests;
