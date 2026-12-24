// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The season chain's reads ([`crate::chain`]): one request per work,
//! for the work and its direct prequels and sequels. Nesting the
//! relations to read several hops at once would multiply the query's
//! cost by the edges of every level, so the walk goes one work at a
//! time, each request paced by the client's rate limiter like any other.
//! What was read is kept for the session, so a chain asked for again
//! from any of its works is read from memory. The cache holds what the
//! tracker answered, adult works included, and every chain built from it
//! leaves them out again by its own call's setting.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Client,
    catalog::{FORMATS, RELEASE_STATUSES, SEASONS, decode_items, from_value, parse_in},
};
use crate::{
    AccessToken, AdultContent, Error, RemoteId,
    chain::{ChainNode, ChainWork, MAX_NEIGHBOURS, SeasonChain},
};

/// One work and its prequels and sequels, with what numbering needs:
/// no titles, images or text.
pub const SEASON_CHAIN: &str = concat!(
    "query SeasonChain($id: Int!) { Media(id: $id, type: ANIME) { ",
    "id isAdult format episodes status season seasonYear ",
    "relations { edges { relationType(version: 2) node { ",
    "id type isAdult format episodes status season seasonYear } } } } }"
);

/// Every operation of this file, with its name, for the schema check.
pub const QUERIES: [(&str, &str); 1] = [("SEASON_CHAIN", SEASON_CHAIN)];

/// Most works whose reads are kept; past it the cache starts over.
pub const MAX_CACHED_WORKS: usize = 512;

/// The session's reads, by work.
pub(super) type Cache = std::sync::Mutex<std::collections::HashMap<RemoteId, ChainNode>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireWork {
    id: Option<u64>,
    #[serde(rename = "type")]
    kind: Option<String>,
    is_adult: Option<bool>,
    format: Option<String>,
    episodes: Option<i64>,
    status: Option<String>,
    season: Option<String>,
    season_year: Option<i64>,
}

impl WireWork {
    fn into_work(self, id: RemoteId) -> ChainWork {
        ChainWork {
            id,
            format: parse_in(&FORMATS, self.format.as_deref()),
            status: parse_in(&RELEASE_STATUSES, self.status.as_deref()),
            episodes: self.episodes.and_then(|n| u32::try_from(n).ok()),
            season: parse_in(&SEASONS, self.season.as_deref()),
            season_year: self.season_year.and_then(|y| u16::try_from(y).ok()),
            adult: self.is_adult,
        }
    }
}

#[derive(Deserialize)]
struct WireChainMedia {
    #[serde(flatten)]
    work: WireWork,
    relations: Option<WireEdges>,
}

#[derive(Deserialize)]
struct WireEdges {
    edges: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireEdge {
    relation_type: Option<String>,
    node: Option<WireWork>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MediaData {
    media: Option<WireChainMedia>,
}

/// Which way an edge points, for the two relations the chain follows.
#[derive(PartialEq)]
enum Way {
    Prequel,
    Sequel,
}

/// The node of a read. The work is the one asked for, whatever id the
/// answer carries; edges to other kinds, to the work itself, without an
/// id or past [`MAX_NEIGHBOURS`] each way are left out.
fn node_of(id: RemoteId, media: WireChainMedia) -> ChainNode {
    let work = media.work.into_work(id);
    let (edges, _) = decode_items(media.relations.and_then(|r| r.edges), |v| {
        let e: WireEdge = from_value(v)?;
        let way = match e.relation_type.as_deref() {
            Some("PREQUEL") => Way::Prequel,
            Some("SEQUEL") => Way::Sequel,
            _ => return Ok(None),
        };
        let Some(node) = e.node else { return Ok(None) };
        if node.kind.as_deref() != Some("ANIME") {
            return Ok(None);
        }
        let Some(other) = node.id.map(RemoteId).filter(|o| *o != id) else {
            return Ok(None);
        };
        Ok(Some((way, node.into_work(other))))
    });
    let mut prequels = Vec::new();
    let mut sequels = Vec::new();
    for (way, w) in edges {
        let list = if way == Way::Prequel {
            &mut prequels
        } else {
            &mut sequels
        };
        if list.len() < MAX_NEIGHBOURS {
            list.push(w);
        }
    }
    ChainNode {
        work,
        prequels,
        sequels,
    }
}

impl Client {
    /// One work's node, from the session's cache or one request.
    fn chain_node(&self, token: Option<&AccessToken>, id: RemoteId) -> Result<ChainNode, Error> {
        let cached = self
            .chain_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .cloned();
        if let Some(node) = cached {
            return Ok(node);
        }
        // The query's id is a 32-bit `Int`: a larger one, which only a
        // broken or hostile answer names, would fail the whole chain as a
        // server error. No such work can be read, so it is not there.
        if i32::try_from(id.0).is_err() {
            return Err(Error::NotFound);
        }
        let d: MediaData = self.run(SEASON_CHAIN, &json!({ "id": id.0 }), token)?;
        let node = node_of(id, d.media.ok_or(Error::NotFound)?);
        let mut cache = self
            .chain_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() >= MAX_CACHED_WORKS {
            cache.clear();
        }
        cache.insert(id, node.clone());
        Ok(node)
    }

    pub(super) fn read_season_chain(
        &self,
        token: Option<&AccessToken>,
        id: RemoteId,
        adult: AdultContent,
    ) -> Result<SeasonChain, Error> {
        crate::chain::build(id, adult, |id| self.chain_node(token, id))
    }
}
