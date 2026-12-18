// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings screen: a section list on the left, the section on the
//! right. Motion has no setting on purpose (#3): it follows the system's
//! reduce-motion preference.

use fluent_bundle::FluentArgs;
use gpui::{
    Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use super::{button, chip, folders::FoldersView, ghost_button, headline, login::LoginView, muted};
use crate::{
    i18n::Translate,
    licences,
    prefs::Prefs,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::Services,
    settings::{PageFit, ReadMode},
    theme::Theme,
};

/// A section of the settings screen, in display order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    /// The tracker account and sync.
    #[default]
    Tracker,
    /// Library folders.
    Library,
    /// Reader defaults.
    Reader,
    /// The player; nothing to set yet.
    Player,
    /// Feeds, from M2.
    Feeds,
    /// Language.
    Appearance,
    /// Version and licences.
    About,
}

impl Section {
    /// Every section, in display order.
    pub const ALL: [Self; 7] = [
        Self::Tracker,
        Self::Library,
        Self::Reader,
        Self::Player,
        Self::Feeds,
        Self::Appearance,
        Self::About,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Tracker => "settings-tracker",
            Self::Library => "settings-library",
            Self::Reader => "settings-reader",
            Self::Player => "settings-player",
            Self::Feeds => "settings-feeds",
            Self::Appearance => "settings-appearance",
            Self::About => "settings-about",
        }
    }
}

/// The settings screen.
pub struct SettingsView {
    section: Section,
    services: Entity<Services>,
    login: Entity<LoginView>,
    folders: Entity<FoldersView>,
    scroll: SmoothScrollHandle,
}

impl SettingsView {
    /// The screen, showing the shared account panel and folder editor.
    pub fn new(
        services: Entity<Services>,
        login: Entity<LoginView>,
        folders: Entity<FoldersView>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        Self {
            section: Section::default(),
            services,
            login,
            folders,
            scroll: SmoothScrollHandle::new(),
        }
    }

    /// The section on screen.
    #[must_use]
    pub fn section(&self) -> Section {
        self.section
    }

    /// The library folders, for tests.
    #[cfg(test)]
    pub(crate) fn folders(&self) -> &Entity<FoldersView> {
        &self.folders
    }

    /// Shows `section`.
    pub fn show(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        cx.notify();
    }

    fn nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .w(px(200.0))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(Section::ALL.map(|section| {
                let on = section == self.section;
                let id = section.id();
                div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .h(theme.layout.control)
                    .px(theme.spacing.md)
                    .flex()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .rounded(px(9.0))
                    .when(on, |d| {
                        d.bg(c.surface_raised)
                            .text_color(c.text)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!on, move |d| {
                        d.text_color(c.text_muted)
                            .hover(move |s| s.text_color(c.text))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.show(section, cx)))
                    .child(cx.t(id))
                    .when(section == Section::Feeds, |d| {
                        d.child(
                            div()
                                .px(px(6.0))
                                .rounded(theme.radii.sm)
                                .bg(c.surface)
                                .text_size(px(11.0))
                                .text_color(c.text_muted)
                                .child(cx.t("settings-later")),
                        )
                    })
            }))
    }

    fn title(text: SharedString, cx: &Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .text_size(theme.text.title)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.colors.text)
            .child(text)
    }

    fn tracker(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let services = self.services.read(cx);
        let has_tracker = services.tracker().is_some();
        let status = services.status().clone();
        let sync = self.services.clone();
        let mut pending = FluentArgs::new();
        pending.set("count", status.pending);
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(Self::title(cx.t("settings-tracker"), cx))
            .child(self.login.clone())
            .when(has_tracker, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.sm)
                        .child(Self::title(cx.t("settings-sync"), cx))
                        .child(
                            div()
                                .debug_selector(|| "settings-pending".into())
                                .child(muted(cx.t_args("settings-pending", &pending), cx)),
                        )
                        .when(status.refused > 0, |d| {
                            let mut args = FluentArgs::new();
                            args.set("count", status.refused);
                            d.child(
                                div()
                                    .debug_selector(|| "settings-refused".into())
                                    .child(muted(cx.t_args("settings-refused", &args), cx)),
                            )
                        })
                        .when_some(status.last_error.clone(), |d, e| {
                            let mut args = FluentArgs::new();
                            args.set("detail", e);
                            d.child(
                                div()
                                    .debug_selector(|| "settings-last-error".into())
                                    .child(muted(cx.t_args("settings-last-error", &args), cx)),
                            )
                        })
                        .child(div().flex().child(ghost_button(
                            "settings-sync-now",
                            cx.t("settings-sync-now"),
                            cx,
                            move |_, _, cx| sync.read(cx).sync_now(),
                        ))),
                )
            })
            .into_any_element()
    }

    fn reader(cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let reader = Prefs::settings(cx).reader;
        let mode = |id: &'static str, m: ReadMode, cx: &Context<Self>| {
            chip(id, cx.t(id), reader.mode == m, cx, move |_, _, cx| {
                Prefs::update(cx, |s| s.reader.mode = m);
            })
            .into_any_element()
        };
        let fit = |id: &'static str, f: PageFit, cx: &Context<Self>| {
            chip(id, cx.t(id), reader.fit == f, cx, move |_, _, cx| {
                Prefs::update(cx, |s| s.reader.fit = f);
            })
            .into_any_element()
        };
        let row = |label: SharedString, controls: gpui::Div| {
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.sm)
                .child(div().text_color(theme.colors.text_sub).child(label))
                .child(controls.flex().gap(theme.spacing.sm))
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(Self::title(cx.t("settings-reader"), cx))
            .child(muted(cx.t("reader-settings-note"), cx))
            .child(row(
                cx.t("reader-mode"),
                div()
                    .child(mode("settings-mode-single", ReadMode::Single, cx))
                    .child(mode("settings-mode-spread", ReadMode::Spread, cx))
                    .child(mode("settings-mode-webtoon", ReadMode::Webtoon, cx)),
            ))
            .child(row(
                cx.t("reader-direction"),
                div()
                    .child(chip(
                        "reader-ltr",
                        cx.t("reader-ltr"),
                        !reader.rtl,
                        cx,
                        |_, _, cx| Prefs::update(cx, |s| s.reader.rtl = false),
                    ))
                    .child(chip(
                        "reader-rtl",
                        cx.t("reader-rtl"),
                        reader.rtl,
                        cx,
                        |_, _, cx| Prefs::update(cx, |s| s.reader.rtl = true),
                    )),
            ))
            .child(row(
                cx.t("reader-fit"),
                div()
                    .child(fit("settings-fit-page", PageFit::Page, cx))
                    .child(fit("settings-fit-width", PageFit::Width, cx))
                    .child(fit("settings-fit-height", PageFit::Height, cx)),
            ))
            .into_any_element()
    }

    fn appearance(cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let language = Prefs::settings(cx).language.clone();
        let choice = |code: Option<&'static str>, text: &str, cx: &Context<Self>| {
            let id = format!("language-{}", code.unwrap_or("system"));
            div()
                .debug_selector({
                    let id = id.clone();
                    move || id
                })
                .child(button(
                    SharedString::from(id),
                    cx.t(text),
                    language.as_deref() == code,
                    cx,
                    move |_, _, cx| Prefs::update(cx, |s| s.language = code.map(str::to_owned)),
                ))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(Self::title(cx.t("settings-appearance"), cx))
            .child(
                div()
                    .text_color(theme.colors.text_sub)
                    .child(cx.t("settings-language")),
            )
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.sm)
                    .child(choice(None, "choice-system", cx))
                    .child(choice(Some("en"), "language-en", cx))
                    .child(choice(Some("es"), "language-es", cx)),
            )
            .into_any_element()
    }

    /// What the About section says, in order: version, licence, the
    /// no-sources statement, and the components with their licences.
    #[must_use]
    pub fn about_text(cx: &gpui::App) -> (Vec<SharedString>, &'static [licences::Component]) {
        let mut version = FluentArgs::new();
        version.set("version", env!("CARGO_PKG_VERSION"));
        (
            vec![
                cx.t_args("about-version", &version),
                cx.t("about-licence"),
                cx.t("about-no-sources"),
            ],
            licences::components(),
        )
    }

    fn about(cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (lines, components) = Self::about_text(cx);
        let [version, licence, no_sources] =
            <[SharedString; 3]>::try_from(lines).unwrap_or_else(|_| unreachable!("three lines"));
        let rows = components.iter().enumerate().map(|(i, component)| {
            div()
                .debug_selector(move || format!("about-licence-{i}"))
                .flex()
                .justify_between()
                .gap(theme.spacing.lg)
                .py(px(6.0))
                .border_b_1()
                .border_color(c.border)
                .text_size(theme.text.small)
                .child(div().text_color(c.text).child(component.name.as_str()))
                .child(
                    div()
                        .text_color(c.text_muted)
                        .child(component.licence.as_str()),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-about"), cx))
            .child(
                div()
                    .debug_selector(|| "about-version".into())
                    .text_color(c.text)
                    .child(version),
            )
            .child(muted(licence, cx))
            .child(muted(no_sources, cx))
            .child(
                div()
                    .pt(theme.spacing.md)
                    .child(Self::title(cx.t("about-third-party"), cx)),
            )
            .child(muted(cx.t("about-third-party-note"), cx))
            .child(
                div()
                    .debug_selector(|| "about-licences".into())
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .into_any_element()
    }

    fn later(title: &str, note: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t(title), cx))
            .child(muted(cx.t(note), cx))
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let body = match self.section {
            Section::Tracker => self.tracker(cx),
            Section::Library => {
                let theme = theme.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.lg)
                    .child(Self::title(cx.t("settings-library"), cx))
                    .child(self.folders.clone())
                    .into_any_element()
            }
            Section::Reader => Self::reader(cx),
            Section::Player => Self::later("settings-player", "settings-player-note", cx),
            Section::Feeds => Self::later("settings-feeds", "settings-feeds-note", cx),
            Section::Appearance => Self::appearance(cx),
            Section::About => Self::about(cx),
        };
        let content = div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .p(theme.spacing.xl)
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(headline(cx.t("settings-title"), cx))
            .child(
                div()
                    .flex()
                    .gap(theme.spacing.xl)
                    .child(self.nav(cx))
                    .child(div().flex_1().min_w_0().max_w(px(720.0)).child(body)),
            );
        div()
            .size_full()
            .child(smooth_scroll(&self.scroll, content))
    }
}

#[cfg(test)]
mod tests;
