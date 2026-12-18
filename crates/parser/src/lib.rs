// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Release-name parsing and matching of releases to media.
//!
//! [`manga`] reads volume and chapter numbers from manga file and folder
//! names; [`release`] reads manga release names from feeds, with their
//! group and tags, on top of it (ADR 0021). Anime release names come in a
//! later milestone; see the roadmap in docs/process.md.

pub mod manga;
pub mod release;
