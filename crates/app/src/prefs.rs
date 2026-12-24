// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings store as a GPUI global, and how a change reaches the parts
//! of the app that depend on it.

use gpui::{App, Global};

use crate::{
    desktop::portal::MotionPreference,
    feeds::find::anime::play::PlayPrefs,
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

    /// How one-click Play picks a release (Settings → Player), its
    /// subtitle languages following the UI language until the user sets
    /// them: what [`crate::feeds::find::anime::play::pick_for_play`]
    /// takes.
    #[must_use]
    pub fn play_prefs(cx: &App) -> PlayPrefs {
        let language = cx.try_global::<I18n>().map_or("en", I18n::language);
        Self::settings(cx).player.play_prefs(language)
    }

    /// What playback takes from Settings → Player, its subtitle
    /// languages following the UI language until the user sets them.
    #[must_use]
    pub fn play_settings(cx: &App) -> crate::services::playback::PlaySettings {
        let language = cx.try_global::<I18n>().map_or("en", I18n::language);
        let settings = Self::settings(cx);
        crate::services::playback::PlaySettings {
            keeps: settings.stream_cache.play,
            ..settings.player.play_settings(language)
        }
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
        // A language change comes from a click inside a window, which GPUI
        // holds while the handler runs; the titles wait until it is free.
        cx.defer(|cx| {
            let title = cx.t("window-title");
            for window in cx.windows() {
                let renamed = window.update(cx, |_, window, _| window.set_window_title(&title));
                if let Err(err) = renamed {
                    tracing::warn!("cannot rename a window: {err:#}");
                }
            }
        });
    }
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use gpui::{Context, IntoElement, Render, TestAppContext, Window};

    use super::*;

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::Empty
        }
    }

    #[gpui::test]
    fn a_language_change_from_inside_a_window_renames_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
        });
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        // Changed from a handler, as the settings screen does: the window is
        // held by GPUI while this runs.
        cx.update(|window, cx| {
            window.set_window_title("stale");
            Prefs::update(cx, |s| s.language = Some("es".into()));
        });
        cx.run_until_parked();
        let expected = cx.update(|_, cx| cx.t("window-title"));
        assert_eq!(cx.window_title().as_deref(), Some(expected.as_str()));
    }

    #[gpui::test]
    fn play_prefs_follow_the_ui_language_until_set(cx: &mut TestAppContext) {
        use parser::{languages::Lang, release::Language};
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            assert_eq!(Prefs::play_prefs(cx), PlayPrefs::for_ui_language("en"));
            cx.set_global(I18n::new("es"));
            assert_eq!(Prefs::play_prefs(cx), PlayPrefs::for_ui_language("es"));
            let english = vec![Lang::plain(Language::English)];
            Prefs::update(cx, |s| {
                s.language = Some("es".into());
                s.player.subtitle_languages = Some(english.clone());
                s.player.min_seeders = 9;
            });
            let prefs = Prefs::play_prefs(cx);
            assert_eq!(prefs.subtitles, english);
            assert_eq!(prefs.min_seeders, 9);
        });
    }
}
