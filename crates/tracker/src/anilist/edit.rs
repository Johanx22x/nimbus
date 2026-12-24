// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writing every field of one entry, and favourites.
//!
//! What the tracker documents, and what it does not (read on 2026-12-18
//! in the official reference, `github.com/AniList/docs`, and an
//! introspected schema with its descriptions):
//!
//! - `SaveMediaListEntry` takes each field as its own argument. One that
//!   is left out is not changed. `score` is "in the user's chosen scoring
//!   method", `scoreRaw` the 100-point value; `repeat` is 0 to 1000 and
//!   `notes` up to 6000 characters. A date is a `FuzzyDateInput` whose
//!   parts may all be null, which is how other open-source clients
//!   clear one; that it clears is inferred from them, not documented.
//! - No server-side side effect is documented: nothing says the server
//!   fills a start or finish date, moves a planned entry to current, sets
//!   the progress to the total or counts a repeat. The open clients all do
//!   these on their side. So the app does too, sending every such field
//!   explicitly ([`domain::entry::with_side_effects`]); if the server ever
//!   fills one by itself, it finds it set, and nothing is applied twice.
//! - How the server turns a 100-point score into the smaller formats is
//!   not documented either. The score is therefore sent in the account's
//!   own format, and read back both in that format (`ownScore: score`,
//!   which "returns the score in the provided format", the owner's when
//!   none is given) and on the 100-point scale. The app's own conversion
//!   ([`domain::entry::FormatScore::to_points`]) uses the same thresholds
//!   as other open-source clients (no code taken from them), and only
//!   orders and compares scores.
//! - `ToggleFavourite` flips the favourite: it is not idempotent. It is
//!   only ever sent after a fresh read of `Media.isFavourite` that differs
//!   from what is wanted, and the state is read again after it: a toggle
//!   made elsewhere at the same moment shows there, and the caller tries
//!   again from a fresh read.

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Client, kind_name, queries, status_name};
use crate::{
    AccessToken, EntryWrite, Error, Favourite, MediaKind, PartialDate, RemoteId, same_list_name,
    valid_list_name,
};

/// The tracker's highest repeat count.
const MAX_REPEAT: u32 = 1_000;

/// The tracker's longest notes, in characters.
const MAX_NOTES: usize = 6_000;

/// Every argument of `SaveMediaListEntry` [`save_vars`] may send, for the
/// schema check.
#[cfg(test)]
pub(crate) const SAVE_ARGS: [&str; 14] = [
    "id",
    "mediaId",
    "status",
    "progress",
    "progressVolumes",
    "customLists",
    "score",
    "scoreRaw",
    "repeat",
    "notes",
    "private",
    "hiddenFromStatusLists",
    "startedAt",
    "completedAt",
];

fn date(d: Option<PartialDate>) -> Value {
    let d = d.unwrap_or_default();
    json!({ "year": d.year, "month": d.month, "day": d.day })
}

/// The variables of the `SaveMediaListEntry` that makes `w`: only the
/// fields it sets.
///
/// # Errors
///
/// [`Error::Invalid`] for a write that sets nothing, volumes on an anime,
/// a repeat or notes beyond the tracker's limits, or a list name
/// [`valid_list_name`] refuses or that is named twice.
pub(super) fn save_vars(w: &EntryWrite) -> Result<Map<String, Value>, Error> {
    if w.is_empty() {
        return Err(Error::Invalid("nothing to save"));
    }
    let mut v = Map::new();
    v.insert("mediaId".into(), json!(w.media.0));
    if let Some(id) = w.entry {
        v.insert("id".into(), json!(id.0));
    }
    if let Some(s) = w.status {
        v.insert("status".into(), json!(status_name(s)));
    }
    if let Some(p) = w.progress {
        v.insert("progress".into(), json!(p));
    }
    if let Some(vol) = w.volumes {
        if w.kind != MediaKind::Manga {
            return Err(Error::Invalid("only manga have volumes"));
        }
        v.insert("progressVolumes".into(), json!(vol));
    }
    match w.score {
        None => {}
        // No score: 0 in any format.
        Some(None) => {
            v.insert("score".into(), json!(0));
        }
        Some(Some(s)) if Some(s.format()) == w.account_format => {
            v.insert("score".into(), json!(s.value()));
        }
        // The account's format changed since the edit: its 100-point copy,
        // which the tracker shows in the new format.
        Some(Some(s)) => {
            v.insert("scoreRaw".into(), json!(s.to_points()));
        }
    }
    if let Some(d) = w.started {
        v.insert("startedAt".into(), date(d));
    }
    if let Some(d) = w.completed {
        v.insert("completedAt".into(), date(d));
    }
    if let Some(r) = w.repeat {
        if r > MAX_REPEAT {
            return Err(Error::Invalid("too many repeats"));
        }
        v.insert("repeat".into(), json!(r));
    }
    if let Some(n) = &w.notes {
        if n.chars().count() > MAX_NOTES {
            return Err(Error::Invalid("the notes are too long"));
        }
        v.insert("notes".into(), json!(n));
    }
    if let Some(p) = w.private {
        v.insert("private".into(), json!(p));
    }
    if let Some(h) = w.hidden {
        v.insert("hiddenFromStatusLists".into(), json!(h));
    }
    if let Some(lists) = &w.custom_lists {
        let mut seen: Vec<&str> = Vec::new();
        for l in lists {
            let n = valid_list_name(l).ok_or(Error::Invalid("not a valid list name"))?;
            if seen.iter().any(|s| same_list_name(s, n)) {
                return Err(Error::Invalid("the same list is named twice"));
            }
            seen.push(n);
        }
        v.insert("customLists".into(), json!(lists));
    }
    Ok(v)
}

/// The variables of the `ToggleFavourite` for one work.
pub(super) fn toggle_vars(kind: MediaKind, media: RemoteId) -> Value {
    match kind {
        MediaKind::Anime => json!({ "animeId": media.0 }),
        MediaKind::Manga => json!({ "mangaId": media.0 }),
    }
}

impl Client {
    pub(super) fn read_favourite(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
    ) -> Result<Favourite, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Data {
            media: Option<Wire>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            is_favourite: Option<bool>,
            is_favourite_blocked: Option<bool>,
        }
        let d: Data = self.run(
            queries::FAVOURITE,
            &json!({ "id": media.0, "type": kind_name(kind) }),
            Some(token),
        )?;
        let m = d.media.ok_or(Error::NotFound)?;
        Ok(Favourite {
            on: m.is_favourite.unwrap_or(false),
            blocked: m.is_favourite_blocked.unwrap_or(false),
        })
    }

    pub(super) fn write_favourite(
        &self,
        token: &AccessToken,
        kind: MediaKind,
        media: RemoteId,
        on: bool,
    ) -> Result<Favourite, Error> {
        let now = self.read_favourite(token, kind, media)?;
        if now.on == on {
            return Ok(now);
        }
        if on && now.blocked {
            return Err(Error::Conflict(
                "the tracker does not let this work be a favourite",
            ));
        }
        let _: Value = self.run(
            queries::TOGGLE_FAVOURITE,
            &toggle_vars(kind, media),
            Some(token),
        )?;
        // Read back: a toggle elsewhere at the same moment undoes this
        // one. What the caller gets is the state now, to try again on.
        self.read_favourite(token, kind, media)
    }
}
