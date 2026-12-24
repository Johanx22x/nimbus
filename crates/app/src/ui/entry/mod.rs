// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Editing the user's own entry of a work, on both work pages: the
//! header's controls, which act at once (status, progress, score, the
//! favourite heart), and the "Edit entry" dialog with the rest, saved
//! together.

pub mod controls;
pub mod dialog;
pub mod header;
pub mod host;
pub mod model;
#[cfg(test)]
mod root_tests;
pub mod score;
pub mod undo;
