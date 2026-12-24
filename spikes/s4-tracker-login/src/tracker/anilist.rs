// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `AniList` adapter: the only file of the spike that knows the tracker.
//!
//! - Login: OAuth implicit grant (no client secret), token in the URL
//!   fragment of the redirect, or copied from the PIN page.
//!   <https://docs.anilist.co/guide/auth/>,
//!   <https://docs.anilist.co/guide/auth/implicit>
//! - API: GraphQL over HTTPS POST with hand-written queries and serde.
//!   <https://docs.anilist.co/guide/auth/authenticated-requests>
//! - Rate limits: `X-RateLimit-Limit` / `-Remaining`; 429 with
//!   `Retry-After` and `X-RateLimit-Reset`.
//!   <https://docs.anilist.co/guide/rate-limiting>

use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    limiter::{Limiter, Observed},
    token::AccessToken,
};

/// Account name of the token in the secret store.
pub const STORE_ACCOUNT: &str = "anilist";
pub const AUTHORIZE_URL: &str = "https://anilist.co/api/v2/oauth/authorize";
/// The redirect URL to register for the copy-and-paste flow.
pub const PIN_REDIRECT: &str = "https://anilist.co/api/v2/oauth/pin";
pub const GRAPHQL_URL: &str = "https://graphql.anilist.co";
/// Documented limit is 90/min; the API has run "degraded" at 30/min since
/// before this spike (docs and the live header, 2026-12-17). Start low;
/// the server's header raises it.
const INITIAL_LIMIT_PER_MIN: u32 = 30;
/// A 429 is retried at most this many times, after waiting as told.
const MAX_RETRIES: u32 = 2;
/// Responses larger than this are refused (a full list is well below).
const MAX_BODY: u64 = 16 * 1024 * 1024;

/// The authorization URL for the implicit grant. The redirect URL is not
/// a parameter: it is whatever is registered for `client_id`.
pub fn authorize_url(client_id: &str, state: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", client_id)
        .append_pair("response_type", "token")
        .append_pair("state", state)
        .finish();
    format!("{AUTHORIZE_URL}?{query}")
}

/// A client id is numeric on this tracker (unverified beyond the ids seen
/// in the docs' URL shape); refuse anything that could smuggle parameters.
pub fn valid_client_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit())
}

/// Claims read from the token, without verifying its signature. Used only
/// to show the expiry and to warn before it; the server stays the judge.
#[derive(Debug, Deserialize)]
pub struct Claims {
    /// Seconds since the epoch. Read as a number of any kind: some JWT
    /// libraries write it with a fraction.
    #[serde(default, deserialize_with = "epoch_secs")]
    pub exp: Option<u64>,
    pub sub: Option<String>,
}

fn epoch_secs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let n: Option<serde_json::Number> = Option::deserialize(d)?;
    Ok(n.and_then(|n| {
        n.as_u64().or_else(|| {
            let f = n.as_f64()?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (0.0..1e15).contains(&f).then(|| f.trunc() as u64)
        })
    }))
}

pub fn claims(token: &AccessToken) -> Option<Claims> {
    let payload = token.expose().split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Seconds left before `exp`, negative if past.
pub fn seconds_left(c: &Claims, now: SystemTime) -> Option<i64> {
    let now = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let exp = i64::try_from(c.exp?).ok()?;
    Some(exp - i64::try_from(now).ok()?)
}

#[derive(Debug)]
pub enum ApiError {
    /// The token is missing, invalid, expired or revoked: log in again.
    Unauthorized,
    /// Still limited after the retries.
    RateLimited,
    /// The API is switched off (documented as HTTP 403 with a message).
    Unavailable(String),
    /// Any other GraphQL or HTTP error, with the server's message.
    Server(u16, String),
    Transport(String),
    Decode(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str("the session is no longer valid; log in again"),
            Self::RateLimited => f.write_str("rate limited by the tracker; try again later"),
            Self::Unavailable(m) => write!(f, "the tracker API is unavailable: {m}"),
            Self::Server(s, m) => write!(f, "tracker error {s}: {m}"),
            Self::Transport(m) => write!(f, "network error: {m}"),
            Self::Decode(m) => write!(f, "unexpected response: {m}"),
        }
    }
}

impl std::error::Error for ApiError {}

#[derive(Debug, Deserialize)]
struct GqlError {
    message: String,
    status: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct GqlResponse<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

pub struct Client {
    agent: ureq::Agent,
    limiter: Arc<Mutex<Limiter>>,
}

impl Client {
    pub fn new() -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            // The bearer token must never follow a redirect anywhere.
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(concat!(
                "teno-s4-spike/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/Johanx22x/teno)"
            ))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            limiter: Arc::new(Mutex::new(Limiter::new(
                INITIAL_LIMIT_PER_MIN,
                Instant::now(),
            ))),
        }
    }

    fn acquire(&self) {
        loop {
            let wait = self
                .limiter
                .lock()
                .expect("limiter lock")
                .wait_time(Instant::now());
            if wait.is_zero() {
                return;
            }
            eprintln!("rate limiter: waiting {:.1} s", wait.as_secs_f64());
            thread::sleep(wait);
        }
    }

    /// Runs one query. Retries 429s as the server says, up to a limit.
    pub fn query<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: &Value,
        token: Option<&AccessToken>,
    ) -> Result<T, ApiError> {
        let body = json!({ "query": query, "variables": variables });
        for _attempt in 0..=MAX_RETRIES {
            self.acquire();
            let mut req = self
                .agent
                .post(GRAPHQL_URL)
                .header("Accept", "application/json");
            if let Some(t) = token {
                req = req.header("Authorization", format!("Bearer {}", t.expose()));
            }
            let mut resp = req
                .send_json(&body)
                .map_err(|e| ApiError::Transport(e.to_string()))?;
            let status = resp.status().as_u16();
            let observed = observe(resp.headers(), status);
            self.limiter.lock().expect("limiter lock").observe(
                observed,
                Instant::now(),
                SystemTime::now(),
            );
            if status == 429 {
                continue;
            }
            let body: Result<Value, String> = resp
                .body_mut()
                .with_config()
                .limit(MAX_BODY)
                .read_json()
                .map_err(|e| e.to_string());
            return decode(status, body);
        }
        Err(ApiError::RateLimited)
    }

    pub fn viewer(&self, token: &AccessToken) -> Result<Viewer, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            viewer: Viewer,
        }
        let d: Data = self.query(VIEWER, &json!({}), Some(token))?;
        Ok(d.viewer)
    }

    /// The whole list of one type, as the tracker groups it.
    pub fn list(
        &self,
        token: Option<&AccessToken>,
        user_id: u64,
        kind: MediaKind,
    ) -> Result<Vec<ListGroup>, ApiError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media_list_collection: Option<Collection>,
        }
        #[derive(Deserialize)]
        struct Collection {
            lists: Vec<ListGroup>,
        }
        let kind = match kind {
            MediaKind::Anime => "ANIME",
            MediaKind::Manga => "MANGA",
        };
        let d: Data = self.query(LIST, &json!({ "userId": user_id, "type": kind }), token)?;
        Ok(d.media_list_collection.map_or_else(Vec::new, |c| c.lists))
    }
}

fn header_u64(h: &ureq::http::HeaderMap, name: &str) -> Option<u64> {
    h.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn observe(h: &ureq::http::HeaderMap, status: u16) -> Observed {
    Observed {
        limit: header_u64(h, "x-ratelimit-limit").and_then(|v| u32::try_from(v).ok()),
        remaining: header_u64(h, "x-ratelimit-remaining").and_then(|v| u32::try_from(v).ok()),
        retry_after: header_u64(h, "retry-after"),
        reset_at: header_u64(h, "x-ratelimit-reset"),
        too_many: status == 429,
    }
}

/// Turns a response into a result. Errors and status are judged before the
/// typed data is decoded, so an error body (`"Viewer": null`, or HTML from
/// a proxy) is reported as what it is, not as a decode failure.
fn decode<T: DeserializeOwned>(status: u16, body: Result<Value, String>) -> Result<T, ApiError> {
    let body = match body {
        Ok(v) => v,
        Err(why) => {
            return Err(match status {
                200..=299 => ApiError::Decode(why),
                401 => ApiError::Unauthorized,
                403 => ApiError::Unavailable(format!("HTTP 403, body not JSON: {why}")),
                s => ApiError::Server(s, "body not JSON".into()),
            });
        }
    };
    let r: GqlResponse<Value> =
        serde_json::from_value(body).map_err(|e| ApiError::Decode(e.to_string()))?;
    let data = classify(status, r)?;
    serde_json::from_value(data).map_err(|e| ApiError::Decode(e.to_string()))
}

fn classify<T>(status: u16, r: GqlResponse<T>) -> Result<T, ApiError> {
    // Measured on 2026-12-17: no token on Viewer gives HTTP 401
    // "Unauthorized."; a malformed or unknown token gives HTTP 400
    // "Invalid token". Both mean the session is gone.
    let unauthorized = status == 401
        || r.errors
            .iter()
            .any(|e| e.status == Some(401) || e.message.eq_ignore_ascii_case("invalid token"));
    if unauthorized {
        return Err(ApiError::Unauthorized);
    }
    if let Some(e) = r.errors.first() {
        let s = e.status.unwrap_or(status);
        if s == 403 {
            return Err(ApiError::Unavailable(e.message.clone()));
        }
        return Err(ApiError::Server(s, e.message.clone()));
    }
    if !(200..300).contains(&status) {
        return Err(ApiError::Server(status, "no error message".into()));
    }
    r.data
        .ok_or_else(|| ApiError::Decode("no data and no errors".into()))
}

const VIEWER: &str = "query { Viewer { id name } }";

const LIST: &str = "query ($userId: Int!, $type: MediaType!) {
  MediaListCollection(userId: $userId, type: $type) {
    lists {
      name
      isCustomList
      status
      entries {
        status
        progress
        media { id episodes chapters title { romaji english } }
      }
    }
  }
}";

#[derive(Debug, Deserialize)]
pub struct Viewer {
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Copy, Debug)]
pub enum MediaKind {
    Anime,
    Manga,
}

#[expect(
    dead_code,
    reason = "parsed to prove the query shape; M1 uses the fields"
)]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListGroup {
    pub name: String,
    pub is_custom_list: Option<bool>,
    pub status: Option<String>,
    pub entries: Vec<ListEntry>,
}

#[expect(
    dead_code,
    reason = "parsed to prove the query shape; M1 uses the fields"
)]
#[derive(Debug, Deserialize)]
pub struct ListEntry {
    pub status: Option<String>,
    pub progress: Option<u32>,
    pub media: Media,
}

#[expect(
    dead_code,
    reason = "parsed to prove the query shape; M1 uses the fields"
)]
#[derive(Debug, Deserialize)]
pub struct Media {
    pub id: u64,
    pub episodes: Option<u32>,
    pub chapters: Option<u32>,
    pub title: Title,
}

#[expect(
    dead_code,
    reason = "parsed to prove the query shape; M1 uses the fields"
)]
#[derive(Debug, Deserialize)]
pub struct Title {
    pub romaji: Option<String>,
    pub english: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_encodes_everything() {
        let u = authorize_url("123", "a+b/c=");
        assert_eq!(
            u,
            "https://anilist.co/api/v2/oauth/authorize?client_id=123&response_type=token&state=a%2Bb%2Fc%3D"
        );
    }

    #[test]
    fn client_id_is_digits() {
        assert!(valid_client_id("12345"));
        assert!(!valid_client_id(""));
        assert!(!valid_client_id("1&redirect_uri=x"));
    }

    #[test]
    fn reads_exp_from_a_fictional_jwt() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"42","exp":2000000000}"#);
        let t = AccessToken::parse(&format!("eyJhbGciOiJSUzI1NiJ9.{payload}.c2ln")).unwrap();
        let c = claims(&t).unwrap();
        assert_eq!(c.exp, Some(2_000_000_000));
        assert_eq!(c.sub.as_deref(), Some("42"));
        let now = UNIX_EPOCH + Duration::from_secs(1_999_999_000);
        assert_eq!(seconds_left(&c, now), Some(1000));
        assert!(claims(&AccessToken::parse("not-a-jwt-at-all-x").unwrap()).is_none());
    }

    #[test]
    fn invalid_token_and_401_mean_log_in_again() {
        let r: GqlResponse<Value> = serde_json::from_str(
            r#"{"data":null,"errors":[{"message":"Invalid token","status":400}]}"#,
        )
        .unwrap();
        assert!(matches!(classify(400, r), Err(ApiError::Unauthorized)));
        let r: GqlResponse<Value> = serde_json::from_str(
            r#"{"errors":[{"message":"Unauthorized.","status":401}],"data":{"Viewer":null}}"#,
        )
        .unwrap();
        assert!(matches!(classify(401, r), Err(ApiError::Unauthorized)));
        let r: GqlResponse<Value> = serde_json::from_str(
            r#"{"errors":[{"message":"User not found","status":404}],"data":null}"#,
        )
        .unwrap();
        assert!(matches!(classify(404, r), Err(ApiError::Server(404, _))));
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ViewerData {
        #[allow(dead_code)]
        viewer: Viewer,
    }

    #[test]
    fn typed_401_with_null_viewer_means_log_in_again() {
        let body: Value = serde_json::from_str(
            r#"{"errors":[{"message":"Unauthorized.","status":401}],"data":{"Viewer":null}}"#,
        )
        .unwrap();
        let r: Result<ViewerData, _> = decode(401, Ok(body));
        assert!(matches!(r, Err(ApiError::Unauthorized)), "{r:?}");
    }

    #[test]
    fn non_json_error_bodies_map_by_status() {
        let r: Result<ViewerData, _> = decode(403, Err("expected value".into()));
        assert!(matches!(r, Err(ApiError::Unavailable(_))), "{r:?}");
        let r: Result<ViewerData, _> = decode(502, Err("expected value".into()));
        assert!(matches!(r, Err(ApiError::Server(502, _))), "{r:?}");
        let r: Result<ViewerData, _> = decode(200, Err("expected value".into()));
        assert!(matches!(r, Err(ApiError::Decode(_))), "{r:?}");
    }

    #[test]
    fn fractional_exp_is_read() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"42","exp":2000000000.25}"#);
        let t = AccessToken::parse(&format!("eyJhbGciOiJSUzI1NiJ9.{payload}.c2ln")).unwrap();
        assert_eq!(claims(&t).unwrap().exp, Some(2_000_000_000));
    }
}
