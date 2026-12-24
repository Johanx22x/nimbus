// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Release-name parsing and matching of releases to media.
//!
//! [`manga`] reads volume and chapter numbers from manga file and folder
//! names; [`release`] reads manga release names from feeds, with their
//! group and tags, on top of it (ADR 0021); [`anime`] reads anime release
//! names: season, episodes, kind, tags, group and CRC32; [`matching`]
//! scores parsed manga release names against a work's titles and
//! compares what they cover with the library; [`episodes`] turns parsed
//! anime numbers into the domain's episode types; [`episode_match`]
//! says which tracker entry and episodes an anime release covers;
//! [`languages`] reads the audio and subtitle languages of an anime
//! release name.

pub mod anime;
pub mod episode_match;
pub mod episodes;
pub mod languages;
pub mod manga;
pub mod matching;
pub mod release;
