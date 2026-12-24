// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The data Home, the palette and the Schedule read from outside the
//! library: airing times and tracker search in one GPUI global, the
//! Schedule's source in another. [`super::Services::start`] sets the real
//! ones, over the tracker's catalogue, when there is a tracker; an app
//! without the globals gets empty ones, and tests set fakes.

use std::sync::Arc;

use gpui::{App, Global};

use super::{
    home::{AiringSource, NoAiring},
    schedule::{FromAiring, ScheduleSource},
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

/// The Schedule's source in use, as a global. Without it the screen reads
/// Home's airing source through [`FromAiring`].
#[derive(Clone)]
pub struct Schedules(pub Arc<dyn ScheduleSource>);

impl Global for Schedules {}

impl Schedules {
    /// The source in use.
    #[must_use]
    pub fn get(cx: &App) -> Arc<dyn ScheduleSource> {
        cx.try_global::<Self>().map_or_else(
            || Arc::new(FromAiring(Upstream::get(cx).airing)) as Arc<dyn ScheduleSource>,
            |s| s.0.clone(),
        )
    }
}
