// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Release-name parsing and matching of releases to media.
//!
//! [`manga`] reads volume and chapter numbers from manga file and folder
//! names; [`release`] reads manga release names from feeds, with their
//! group and tags, on top of it (ADR 0021); [`matching`] scores parsed
//! release names against a work's titles and compares what they cover
//! with the library. Anime release names come in a
//! later milestone; see the roadmap in docs/process.md.

pub mod manga;
pub mod matching;
pub mod release;
