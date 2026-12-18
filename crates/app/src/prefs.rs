// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings store as a GPUI global, and how a change reaches the parts
//! of the app that depend on it.

use gpui::{App, Global};

use crate::{
    desktop::portal::MotionPreference,
    i18n::{self, I18n, Translate},
    scroll::ScrollMotion,
    settings::{Settings, SettingsStore},
};

/// The loaded settings plus the system preferences they may follow.
pub struct Prefs {
    store: SettingsStore,
    system_motion: MotionPreference,
}

impl Global for Prefs {}

impl Prefs {
    /// Wraps a loaded store.
    #[must_use]
    pub fn new(store: SettingsStore) -> Self {
        Self {
            store,
            system_motion: MotionPreference::NoPreference,
        }
    }

    /// The current settings.
    #[must_use]
    pub fn settings(cx: &App) -> &Settings {
        cx.global::<Self>().store.get()
    }

    /// The system's reduce-motion preference, as last read.
    #[must_use]
    pub fn system_motion(cx: &App) -> MotionPreference {
        cx.global::<Self>().system_motion
    }

    /// Records the system's reduce-motion preference and applies it.
    pub fn set_system_motion(preference: MotionPreference, cx: &mut App) {
        cx.global_mut::<Self>().system_motion = preference;
        // GPUI's own animations follow the system preference too.
        cx.set_reduce_motion(preference == MotionPreference::Reduced);
        apply(cx);
    }

    /// Changes the settings, saves them and applies the result.
    pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let prefs = cx.global_mut::<Self>();
        prefs.store.update(change);
        if let Err(err) = prefs.store.save() {
            tracing::warn!("cannot save {}: {err}", prefs.store.path().display());
        }
        apply(cx);
    }

    /// Changes the settings in memory and saves them, without re-applying:
    /// for state that only matters at the next start, such as window size.
    pub fn record(cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let prefs = cx.global_mut::<Self>();
        prefs.store.update(change);
        if let Err(err) = prefs.store.save() {
            tracing::warn!("cannot save {}: {err}", prefs.store.path().display());
        }
    }
}

/// Pushes the settings into the globals that views read, then redraws.
pub fn apply(cx: &mut App) {
    let prefs = cx.global::<Prefs>();
    let motion = ScrollMotion::for_system(prefs.system_motion);
    let language = i18n::negotiate(prefs.store.get().language.as_deref(), &|key| {
        std::env::var(key).ok()
    });
    cx.set_global(motion);
    if cx
        .try_global::<I18n>()
        .is_none_or(|i18n| i18n.language() != language)
    {
        cx.set_global(I18n::new(language));
        let title = cx.t("window-title");
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.set_window_title(&title));
        }
    }
    cx.refresh_windows();
}
