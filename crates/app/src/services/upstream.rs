// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The data Home and the palette read from outside the library: airing
//! times and tracker search, as one GPUI global. [`super::Services::start`]
//! sets the real ones, over the tracker's catalogue, when there is a
//! tracker; an app without the global gets empty ones, and tests set
//! fakes.

use std::sync::Arc;

use gpui::{App, Global};

use super::{
    home::{AiringSource, NoAiring},
    search::{NoSearch, SearchSource},
};

/// The airing and search sources in use.
#[derive(Clone)]
pub struct Upstream {
    /// Airing times.
    pub airing: Arc<dyn AiringSource>,
    /// Tracker search.
    pub search: Arc<dyn SearchSource>,
}

impl Default for Upstream {
    fn default() -> Self {
        Self {
            airing: Arc::new(NoAiring),
            search: Arc::new(NoSearch),
        }
    }
}

impl Global for Upstream {}

impl Upstream {
    /// The sources in use: the global, or empty ones without it.
    #[must_use]
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }
}
