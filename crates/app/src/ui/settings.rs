// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The settings screen: a section list on the left, the section on the
//! right, as the prototype draws it. Motion has no setting on purpose (#3): it follows the system's
//! reduce-motion preference.

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px, relative,
};

use super::{
    feeds::FeedsView,
    focusable,
    folders::FoldersView,
    ghost_button, headline, hint,
    icons::{Icon, icon},
    layout::{self, ContentBox, page_row},
    login::LoginView,
    segmented, state_panel,
};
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
    /// Where downloads go and how the download engine reaches the
    /// network.
    Network,
    /// Language.
    Appearance,
    /// Version and licences.
    About,
}

impl Section {
    /// Every section, in display order.
    pub const ALL: [Self; 8] = [
        Self::Tracker,
        Self::Library,
        Self::Reader,
        Self::Player,
        Self::Feeds,
        Self::Network,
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
            Self::Network => "settings-network",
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
    feeds: Entity<FeedsView>,
    network: Entity<NetworkView>,
    scroll: SmoothScrollHandle,
    /// Whether RAR, 7z and tar archives are repacked without a sandbox
    /// (ADR 0028); blocks, so asked off the UI thread once Library is
    /// first shown.
    unsandboxed_check: fn() -> bool,
    /// What [`Self::unsandboxed_check`] said; `None` until it answers.
    unsandboxed: Option<bool>,
    unsandboxed_task: Option<gpui::Task<()>>,
}

/// The real check, outside tests: they must not run the system's tools.
#[cfg(not(test))]
const UNSANDBOXED: fn() -> bool = crate::services::repack::Repacker::unsandboxed;
#[cfg(test)]
const UNSANDBOXED: fn() -> bool = || false;

impl SettingsView {
    /// The screen, showing the shared account panel, folder editor and
    /// feeds.
    pub fn new(
        services: Entity<Services>,
        login: Entity<LoginView>,
        folders: Entity<FoldersView>,
        feeds: Entity<FeedsView>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        // The feed editor opens over the whole screen.
        cx.observe(&feeds, |_, _, cx| cx.notify()).detach();
        let network = cx.new(|cx| NetworkView::new(services.clone(), cx));
        Self {
            section: Section::default(),
            services,
            login,
            folders,
            feeds,
            network,
            scroll: SmoothScrollHandle::new(),
            unsandboxed_check: UNSANDBOXED,
            unsandboxed: None,
            unsandboxed_task: None,
        }
    }

    /// Replaces the sandbox check, for tests.
    #[cfg(test)]
    pub(crate) fn set_unsandboxed_check(&mut self, check: fn() -> bool) {
        self.unsandboxed_check = check;
    }

    /// Asks once, off the UI thread, whether archives are repacked
    /// without a sandbox.
    fn check_sandbox(&mut self, cx: &mut Context<Self>) {
        if self.unsandboxed.is_some() || self.unsandboxed_task.is_some() {
            return;
        }
        let check = self.unsandboxed_check;
        let answer = cx.background_spawn(async move { check() });
        self.unsandboxed_task = Some(cx.spawn(async move |this, cx| {
            let unsandboxed = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.unsandboxed = Some(unsandboxed);
                this.unsandboxed_task = None;
                cx.notify();
            });
        }));
    }

    /// Settings → Library: the folders, and one line when archives are
    /// repacked without a sandbox.
    fn library(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.check_sandbox(cx);
        let theme = Theme::get(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-library"), cx))
            .child(self.folders.clone())
            .when(self.unsandboxed == Some(true), |d| {
                d.child(
                    div()
                        .debug_selector(|| "settings-repack-unsandboxed".into())
                        .text_color(theme.colors.text_muted)
                        .child(cx.t("settings-repack-unsandboxed")),
                )
            })
            .into_any_element()
    }

    /// The feeds list.
    #[must_use]
    pub fn feeds(&self) -> &Entity<FeedsView> {
        &self.feeds
    }

    /// Settings → Network and downloads.
    #[must_use]
    pub fn network(&self) -> &Entity<NetworkView> {
        &self.network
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

    /// The section list: 40 px rows, the one on screen raised. In a
    /// column beside the section when `beside`, else a wrapping row above
    /// it.
    fn nav(&self, beside: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        div()
            .debug_selector(|| "settings-nav".into())
            .when(beside, |d| d.w(NAV_WIDTH).flex_none().flex_col())
            .when(!beside, |d| d.w_full().flex_wrap())
            .flex()
            .gap(px(2.0))
            .children(Section::ALL.map(|section| {
                let on = section == self.section;
                let id = section.id();
                let el = div()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .min_h(px(40.0))
                    .px(theme.spacing.md)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.0))
                    .rounded(theme.radii.chip)
                    .text_size(theme.text.body)
                    .line_height(relative(theme.line.control))
                    .whitespace_nowrap()
                    .when(on, |d| {
                        d.bg(c.surface_raised)
                            .text_color(c.text)
                            .font_weight(theme.weights.semibold)
                    })
                    .when(!on, move |d| {
                        d.text_color(c.text_sub)
                            .hover(move |s| s.bg(c.surface).text_color(c.text))
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.show(section, cx)))
                    .child(cx.t(id));
                focusable(el, &theme)
            }))
    }

    /// A section's heading: 21 px, weight 800.
    fn title(text: SharedString, cx: &Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        div()
            .text_size(px(21.0))
            .font_weight(theme.weights.heavy)
            .line_height(relative(theme.line.tight))
            .text_color(theme.colors.text)
            .child(text)
    }

    /// A heading inside a section, as the prototype's `h2`.
    fn subtitle(text: SharedString, cx: &Context<Self>) -> impl IntoElement {
        div().pt(px(14.0)).child(super::section_title(text, cx))
    }

    fn tracker(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let services = self.services.read(cx);
        let has_tracker = services.tracker().is_some();
        let status = services.status().clone();
        let sync = self.services.clone();
        let cache = self.catalog_cache(cx);
        let mut pending = FluentArgs::new();
        pending.set("count", status.pending);
        let mut rows = vec![
            row(
                div()
                    .debug_selector(|| "settings-pending".into())
                    .child(cx.t_args("settings-pending", &pending)),
                Some(cx.t("settings-pending-hint")),
                None,
                cx,
            )
            .into_any_element(),
        ];
        if status.refused > 0 {
            let mut args = FluentArgs::new();
            args.set("count", status.refused);
            rows.push(
                row(
                    div()
                        .debug_selector(|| "settings-refused".into())
                        .child(cx.t_args("settings-refused", &args)),
                    Some(cx.t("settings-refused-hint")),
                    None,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(e) = status.last_error.clone() {
            let mut args = FluentArgs::new();
            args.set("detail", e);
            rows.push(
                row(
                    div()
                        .debug_selector(|| "settings-last-error".into())
                        .flex()
                        .items_center()
                        .gap(theme.spacing.sm)
                        .text_color(c.error)
                        .child(icon(Icon::Alert, 16.0, c.error))
                        .child(cx.t_args("settings-last-error", &args)),
                    None,
                    None,
                    cx,
                )
                .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-tracker"), cx))
            .child(self.login.clone())
            .when(has_tracker, |d| {
                d.child(
                    div()
                        .debug_selector(|| "settings-sync".into())
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.md)
                        .child(Self::subtitle(cx.t("settings-sync"), cx))
                        .child(panel(rows, cx))
                        .child(div().flex().child(ghost_button(
                            "settings-sync-now",
                            cx.t("settings-sync-now"),
                            cx,
                            move |_, _, cx| sync.read(cx).sync_now(),
                        ))),
                )
            })
            .children(cache)
            .into_any_element()
    }

    /// The saved tracker data: how much there is, and a button that
    /// empties it. `None` without a tracker.
    fn catalog_cache(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let theme = Theme::get(cx).clone();
        let services = self.services.read(cx);
        services.catalog()?;
        let bytes = services.catalog_cache_size();
        let mut args = FluentArgs::new();
        args.set("megabytes", megabytes(bytes));
        let entity = self.services.clone();
        let size = row(
            div()
                .debug_selector(|| "settings-cache-size".into())
                .child(cx.t_args("settings-cache-size", &args)),
            Some(cx.t("settings-cache-hint")),
            None,
            cx,
        )
        .into_any_element();
        Some(
            div()
                .debug_selector(|| "settings-cache".into())
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(Self::subtitle(cx.t("settings-cache"), cx))
                .child(panel(vec![size], cx))
                .child(div().flex().child(ghost_button(
                    "settings-cache-clear",
                    cx.t("settings-cache-clear"),
                    cx,
                    move |_, _, cx| entity.update(cx, |s, cx| s.clear_catalog_cache(cx)),
                )))
                .into_any_element(),
        )
    }

    fn reader(cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let reader = Prefs::settings(cx).reader;
        let modes = [
            (ReadMode::Single, "settings-mode-single"),
            (ReadMode::Spread, "settings-mode-spread"),
            (ReadMode::Webtoon, "settings-mode-webtoon"),
        ];
        let fits = [
            (PageFit::Page, "settings-fit-page"),
            (PageFit::Width, "settings-fit-width"),
            (PageFit::Height, "settings-fit-height"),
        ];
        let mode = segmented(
            &modes.map(|(_, id)| (id, cx.t(id))),
            modes
                .iter()
                .position(|(m, _)| *m == reader.mode)
                .unwrap_or(0),
            cx,
            move |ix, cx| Prefs::update(cx, |s| s.reader.mode = modes[ix].0),
        );
        let direction = segmented(
            &[
                ("reader-ltr", cx.t("reader-ltr")),
                ("reader-rtl", cx.t("reader-rtl")),
            ],
            usize::from(reader.rtl),
            cx,
            |ix, cx| Prefs::update(cx, |s| s.reader.rtl = ix == 1),
        );
        let fit = segmented(
            &fits.map(|(_, id)| (id, cx.t(id))),
            fits.iter().position(|(f, _)| *f == reader.fit).unwrap_or(0),
            cx,
            move |ix, cx| {
                Prefs::update(cx, |s| {
                    s.reader.fit = fits[ix].0;
                    // A new default holds for every mode again.
                    s.reader_layout.fits.clear();
                });
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-reader"), cx))
            .child(hint(cx.t("reader-settings-note"), cx))
            .child(panel(
                vec![
                    row(div().child(cx.t("reader-mode")), None, Some(mode), cx).into_any_element(),
                    row(
                        div().child(cx.t("reader-direction")),
                        None,
                        Some(direction),
                        cx,
                    )
                    .into_any_element(),
                    row(div().child(cx.t("reader-fit")), None, Some(fit), cx).into_any_element(),
                ],
                cx,
            ))
            .into_any_element()
    }

    fn appearance(cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let language = Prefs::settings(cx).language.clone();
        let choices: [(Option<&'static str>, &'static str, &'static str); 3] = [
            (None, "language-system", "choice-system"),
            (Some("en"), "language-en", "language-en"),
            (Some("es"), "language-es", "language-es"),
        ];
        let picked = choices
            .iter()
            .position(|(code, _, _)| language.as_deref() == *code)
            .unwrap_or(0);
        let control = segmented(
            &choices.map(|(_, id, label)| (id, cx.t(label))),
            picked,
            cx,
            move |ix, cx| {
                let code = choices[ix].0;
                Prefs::update(cx, |s| s.language = code.map(str::to_owned));
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-appearance"), cx))
            .child(panel(
                vec![
                    row(
                        div().child(cx.t("settings-language")),
                        Some(cx.t("settings-language-hint")),
                        Some(control),
                        cx,
                    )
                    .into_any_element(),
                ],
                cx,
            ))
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
        let rows: Vec<gpui::AnyElement> = components
            .iter()
            .enumerate()
            .map(|(i, component)| {
                div()
                    .debug_selector(move || format!("about-licence-{i}"))
                    .min_h(px(44.0))
                    .px(px(18.0))
                    .py(theme.spacing.sm)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme.spacing.lg)
                    .when(i + 1 < components.len(), |d| {
                        d.border_b_1().border_color(c.border)
                    })
                    .text_size(theme.text.caption)
                    .child(
                        div()
                            .min_w_0()
                            .text_color(c.text)
                            .child(component.name.as_str()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(c.text_muted)
                            .child(component.licence.as_str()),
                    )
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t("settings-about"), cx))
            .child(
                div()
                    .p(px(18.0))
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.sm)
                    .rounded(theme.radii.xl)
                    .bg(c.surface)
                    .child(
                        div()
                            .debug_selector(|| "about-version".into())
                            .font_weight(theme.weights.bold)
                            .text_color(c.text)
                            .child(version),
                    )
                    .child(hint(licence, cx))
                    .child(hint(no_sources, cx)),
            )
            .child(Self::subtitle(cx.t("about-third-party"), cx))
            .child(hint(cx.t("about-third-party-note"), cx))
            .child(
                div()
                    .debug_selector(|| "about-licences".into())
                    .flex()
                    .flex_col()
                    .rounded(theme.radii.xl)
                    .bg(c.surface)
                    .children(rows),
            )
            .into_any_element()
    }

    /// A section with nothing to set yet: the prototype's "arrives later"
    /// panel.
    fn later(title: &str, note: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(Self::title(cx.t(title), cx))
            .child(state_panel(
                "settings-later",
                None,
                cx.t("settings-later-title"),
                Some(cx.t(note)),
                cx,
            ))
            .into_any_element()
    }

    /// The screen in an area `area` wide: the section list and the
    /// section, centred in the content box, the section at most
    /// [`SECTION_MAX`] wide.
    fn page(&mut self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        let beside = cb.width >= NAV_WIDTH + NAV_GAP + SECTION_MIN;
        let body = match self.section {
            Section::Tracker => self.tracker(cx),
            Section::Library => self.library(cx),
            Section::Reader => Self::reader(cx),
            Section::Player => Self::later("settings-player", "settings-player-note", cx),
            Section::Feeds => div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(Self::title(cx.t("settings-feeds"), cx))
                .child(self.feeds.clone())
                .into_any_element(),
            Section::Network => div()
                .flex()
                .flex_col()
                .gap(theme.spacing.md)
                .child(Self::title(cx.t("settings-network"), cx))
                .child(self.network.clone())
                .into_any_element(),
            Section::Appearance => Self::appearance(cx),
            Section::About => Self::about(cx),
        };
        let section = div()
            .debug_selector(|| "settings-section".into())
            .flex_1()
            .min_w_0()
            .max_w(SECTION_MAX)
            .child(body);
        let heading = div()
            .pb(theme.spacing.lg)
            .child(headline(cx.t("settings-title"), cx));
        let group = if beside {
            div()
                .flex()
                .gap(NAV_GAP)
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(heading)
                        .child(self.nav(true, cx)),
                )
                .child(section)
        } else {
            div()
                .flex()
                .flex_col()
                .gap(theme.spacing.xl)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(heading)
                        .child(self.nav(false, cx)),
                )
                .child(section)
        };
        let content = div().w_full().flex().justify_center().child(
            div()
                .debug_selector(|| "settings-content".into())
                .w_full()
                .max_w(NAV_WIDTH + NAV_GAP + SECTION_MAX)
                .child(group),
        );
        let scroller = div()
            .id("settings")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .pt(theme.layout.page_top)
            .pb(theme.layout.page_bottom)
            .child(page_row(cb, content));
        div()
            .size_full()
            .child(super::scrollbar::scrollbar(
                "settings",
                self.scroll.handle(),
                smooth_scroll(&self.scroll, scroller),
            ))
            .into_any_element()
    }
}

/// `bytes` in megabytes, to one decimal: the size the cache row shows.
fn megabytes(bytes: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "a size to one decimal")]
    let mb = bytes as f64 / (1024.0 * 1024.0);
    format!("{mb:.1}")
}

/// The section list's width beside the section.
const NAV_WIDTH: Pixels = px(220.0);
/// The space between the section list and the section.
const NAV_GAP: Pixels = px(24.0);
/// The widest a section gets, as the prototype's `.set`.
const SECTION_MAX: Pixels = px(760.0);
/// The least room for a section beside the list; under it the list goes
/// above.
const SECTION_MIN: Pixels = px(480.0);

/// A settings panel: a surface with rounded corners, its rows divided by
/// rules.
fn panel(rows: Vec<gpui::AnyElement>, cx: &gpui::App) -> impl IntoElement {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let last = rows.len().saturating_sub(1);
    div()
        .flex()
        .flex_col()
        .rounded(theme.radii.xl)
        .bg(c.surface)
        .children(rows.into_iter().enumerate().map(move |(i, r)| {
            div()
                .when(i < last, |d| d.border_b_1().border_color(c.border))
                .child(r)
        }))
}

/// One setting: its label (weight 550) and an optional hint on the left,
/// its control on the right; the control goes under the label when the
/// row is too narrow for both.
fn row(
    label: gpui::Div,
    hint_text: Option<SharedString>,
    control: Option<gpui::Div>,
    cx: &gpui::App,
) -> gpui::Div {
    let theme = Theme::get(cx);
    div()
        .min_h(px(66.0))
        .px(px(18.0))
        .py(px(10.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(theme.spacing.lg)
        .gap_y(theme.spacing.sm)
        .child(
            div()
                .flex_1()
                .min_w(px(200.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    label
                        .text_size(theme.text.body)
                        .font_weight(FontWeight(550.0))
                        .text_color(theme.colors.text),
                )
                .when_some(hint_text, |d, h| d.child(hint(h, cx))),
        )
        .children(control)
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let theme = Theme::get(cx).clone();
        let editor = self.feeds.read(cx).editor().cloned();
        div()
            .relative()
            .size_full()
            .child(
                layout::measured(move |size, window, cx| {
                    view.update(cx, |this, cx| this.page(size.width, window, cx))
                })
                .size_full(),
            )
            .when_some(editor, |d, editor| {
                d.child(
                    div()
                        .id("feed-editor-backdrop")
                        .debug_selector(|| "feed-editor-backdrop".into())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(theme.layout.page_pad.0)
                        .bg(theme.colors.backdrop)
                        .occlude()
                        .child(editor),
                )
            })
    }
}

pub mod network;
#[cfg(test)]
mod tests;

use network::NetworkView;
