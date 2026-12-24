// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page of a work that is not in the user's lists, such as a search
//! hit: read-only, from the tracker's catalogue. Banner, cover, title,
//! format, season, counts, release status, the other titles and the
//! synopsis (plain text, as the tracker crate leaves it, cut short until
//! "Read more"), with the same back button as the work page. The header
//! is the work page's ([`work_header`]); under it come the tabs, the
//! side panel and each tab's sections ([`work_details`](super::work_details)).
//!
//! The sections are read only after the work's page arrived and only
//! while the page is shown; each is kept per work in memory, under the
//! session it was read with, so coming back to a work or a tab draws at
//! once.
//!
//! A work not in the lists can be added from the header: "Add to
//! Planning", or another status from the menu beside it. The add goes
//! through the outbox ([`Services::add_to_list`]), so it shows in the
//! lists at once, waits offline and is sent by the sync worker; if the
//! tracker refuses it, it comes off the lists again and the header says
//! so. Signed out, or before the account is confirmed, the action is
//! shown disabled with the reason.

use fluent_bundle::FluentArgs;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement,
    IntoElement, ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder as _, px,
};
use tracker::{
    Error, ListEntry, ListStatus, MediaDetails, MediaKind as RemoteKind, ReleaseStatus,
    TitleLanguage, sync::WorkKey as RemoteKey,
};

use super::{
    Back, ButtonKind, Navigate, action_button, cover,
    entry::{
        header::EntryHeader,
        host::{self as entry_host, OpenEntryDialog},
    },
    kind_badge,
    layout::{self, ContentBox, page_row},
    muted, primary_button,
    select::{Select, SelectEvent},
    tracked::{Tracked, TrackedHost},
    work_details::{self as details, Main, Part, Sections, Tab},
    work_header::{self, Header},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{AddBlocked, AddFailure, Changed, Services, convert, covers, sync::ListAdd},
    theme::Theme,
};

/// Why a page could not be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The content policy hides it.
    Hidden,
    /// The tracker has no such work.
    NotFound,
    /// The tracker could not be reached, or asked to wait.
    Offline,
    /// No tracker, or one without work pages.
    Unavailable,
    /// Anything else.
    Other,
}

impl Failure {
    pub(super) fn of(e: &Error) -> Self {
        match e {
            Error::AdultHidden => Self::Hidden,
            Error::NotFound => Self::NotFound,
            Error::Unsupported(_) => Self::Unavailable,
            e if e.is_transient() => Self::Offline,
            _ => Self::Other,
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Hidden => "remote-work-hidden",
            Self::NotFound => "remote-work-not-found",
            Self::Offline => "remote-work-offline",
            Self::Unavailable => "remote-work-unavailable",
            Self::Other => "remote-work-failed",
        }
    }
}

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageState {
    /// Nothing open.
    Idle,
    /// Waiting for the tracker.
    Loading,
    /// The work.
    Ready(Box<MediaDetails>),
    /// It could not be shown.
    Failed(Failure),
}

/// The page.
pub struct RemoteWorkView {
    /// The app's services, for the account's title language.
    services: Entity<Services>,
    images: Entity<ImageCache>,
    back_label: SharedString,
    scroll: SmoothScrollHandle,
    /// The work's page and its sections.
    tracked: Tracked,
    /// The menu of the other statuses a work can be added with.
    add_as: Entity<Select>,
    /// The entry's controls: status, progress, score, favourite, edit.
    entry_header: Entity<EntryHeader>,
    /// "Find volumes", which takes focus back when its panel closes.
    find_focus: gpui::FocusHandle,
}

/// The statuses the menu beside "Add to Planning" offers, in its order.
const ADD_AS: [ListStatus; 4] = [
    ListStatus::Current,
    ListStatus::Completed,
    ListStatus::Paused,
    ListStatus::Dropped,
];

/// The menu's labels for works of `kind`.
fn add_as_options(kind: RemoteKind, cx: &App) -> Vec<SharedString> {
    let tab = convert::remote_tab(kind);
    ADD_AS
        .iter()
        .map(|s| super::library::status_label(*s, tab, cx))
        .collect()
}

impl EventEmitter<Back> for RemoteWorkView {}
impl EventEmitter<Navigate> for RemoteWorkView {}
impl EventEmitter<super::discover::OpenDiscover> for RemoteWorkView {}
impl EventEmitter<OpenEntryDialog> for RemoteWorkView {}
impl EventEmitter<super::find_volumes::OpenFindVolumes> for RemoteWorkView {}
impl EventEmitter<super::find_episodes::OpenFindEpisodes> for RemoteWorkView {}

impl TrackedHost for RemoteWorkView {
    fn tracked(&mut self) -> &mut Tracked {
        &mut self.tracked
    }

    fn tracked_changed(&mut self, part: Option<Part>, cx: &mut Context<Self>) {
        // The page read says whether the work is safe to favourite.
        if part.is_none()
            && let PageState::Ready(d) = self.tracked.state()
        {
            let media = d.card.media.clone();
            let key = tracker::sync::WorkKey {
                kind: media.kind,
                id: media.id,
            };
            let cover = covers::best(&d.card.cover);
            self.services.update(cx, |s, cx| {
                s.note_work(&media);
                s.note_cover(key, cover, cx);
            });
        }
    }
}

impl RemoteWorkView {
    /// A page with nothing open.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        // An image arrived: redrawn only while on screen; shown again, the
        // page redraws anyway.
        cx.observe(&images, |this, _, cx| {
            if this.tracked.visible() {
                cx.notify();
            }
        })
        .detach();
        // A sign-in, sign-out or another account may change what the page
        // may show: read it again under the new session.
        cx.subscribe(&services, |this, _, changed, cx| {
            if *changed == Changed::Status && this.tracked.reload_if_stale(cx) {
                cx.notify();
            }
            // New lists may come with another title language.
            if *changed == Changed::Library {
                cx.notify();
            }
        })
        .detach();
        let add_as = cx.new(|cx| {
            Select::new(
                "remote-work-add-as",
                add_as_options(RemoteKind::Anime, cx),
                None,
                cx.t("remote-work-add-as"),
                cx,
            )
            .compact()
        });
        cx.subscribe(&add_as, |this, select, SelectEvent::Picked(ix), cx| {
            select.update(cx, |s, cx| s.set_selected(None, cx));
            if let Some(status) = ADD_AS.get(*ix).copied() {
                this.add(status, cx);
            }
        })
        .detach();
        let entry_header = cx.new(EntryHeader::new);
        entry_host::wire(
            &entry_header,
            services.clone(),
            |this: &Self, cx| this.entry_target(cx),
            cx,
        );
        let scroll = SmoothScrollHandle::new();
        Self {
            images,
            back_label: SharedString::default(),
            tracked: Tracked::new(services.clone(), scroll.clone(), cx),
            scroll,
            services,
            add_as,
            entry_header,
            find_focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// The work open, as the "Edit entry" dialog names it.
    fn entry_target(&self, cx: &App) -> Option<OpenEntryDialog> {
        let PageState::Ready(d) = self.tracked.state() else {
            return None;
        };
        let language = self.services.read(cx).title_language();
        Some(OpenEntryDialog {
            key: RemoteKey {
                kind: d.card.media.kind,
                id: d.card.media.id,
            },
            title: d
                .card
                .media
                .title
                .preferred_in(language)
                .unwrap_or("?")
                .to_owned(),
            cover: covers::best(&d.card.cover),
        })
    }

    /// The entry's controls, for tests.
    #[must_use]
    pub fn entry_header(&self) -> &Entity<EntryHeader> {
        &self.entry_header
    }

    /// Adds the open work to the lists with `status`, if it may be added.
    pub fn add(&mut self, status: ListStatus, cx: &mut Context<Self>) {
        let PageState::Ready(d) = self.tracked.state() else {
            return;
        };
        let key = RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        };
        let media = d.card.media.clone();
        let cover = covers::best(&d.card.cover);
        let banner = d.banner.clone();
        let listed = d.list_entry.is_some();
        self.services.update(cx, |s, cx| {
            if listed || s.listed(key).is_some() {
                return;
            }
            if let Ok(owner) = s.can_add(&media) {
                s.add_to_list(
                    &ListAdd {
                        media,
                        status,
                        cover,
                        banner,
                        owner,
                    },
                    cx,
                );
            }
        });
        cx.notify();
    }

    /// The work's entry in the lists: as the lists hold it now, which
    /// follows an add at once, else as the page read it.
    fn entry(&self, d: &MediaDetails, cx: &App) -> Option<ListEntry> {
        let key = RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        };
        self.services
            .read(cx)
            .listed(key)
            .or(d.list_entry.as_ref())
            .cloned()
    }

    /// Tells the page whether it is on screen. Hidden, it stops its
    /// section reads; shown again, it reads what it still lacks.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            self.dismiss_note(cx);
        }
        self.tracked.set_visible(visible, cx);
    }

    /// The tab shown.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tracked.tab()
    }

    /// The sections of the open work, as read so far.
    #[must_use]
    pub fn sections(&self) -> Option<&Sections> {
        self.tracked.sections()
    }

    /// Shows `tab`, reading what it needs.
    pub fn pick_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tracked.pick_tab(tab, cx);
    }

    /// Reads the next page of the characters or the staff.
    pub fn more(&mut self, part: Part, cx: &mut Context<Self>) {
        self.tracked.more(part, cx);
    }

    /// The page's scroll, for tests.
    #[cfg(test)]
    pub(crate) fn scroll_handle(&self) -> gpui::ScrollHandle {
        self.scroll.handle().clone()
    }

    /// The Episodes tab's list, for tests.
    #[cfg(test)]
    pub(crate) fn nav(&self) -> &crate::ui::episode_list::EpisodeNav {
        self.tracked.nav()
    }

    /// Sets the clock the page reads, for tests.
    #[cfg(test)]
    pub(crate) fn set_now(&mut self, now: u64) {
        self.tracked.set_now(now);
    }

    /// Opens `key`, reading it from the tracker unless it is already
    /// shown. `back_label` names where the back button returns.
    pub fn open(&mut self, key: RemoteKey, back_label: SharedString, cx: &mut Context<Self>) {
        self.back_label = back_label;
        let same = matches!(self.tracked.state(), PageState::Ready(d)
            if d.card.media.kind == key.kind && d.card.media.id == key.id);
        if !same {
            self.dismiss_note(cx);
        }
        self.tracked.open(key, cx);
        let options = add_as_options(key.kind, cx);
        self.add_as.update(cx, |s, cx| {
            s.close(cx);
            s.set_options(options, cx);
        });
        cx.notify();
    }

    /// What the page shows, for tests.
    #[must_use]
    pub fn state(&self) -> &PageState {
        self.tracked.state()
    }

    fn back_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let on_click = cx.listener(|_, _, _, cx| cx.emit(Back));
        work_header::back_button(
            "work-back",
            work_header::short_label(&self.back_label),
            &self.back_label,
            cx,
            on_click,
        )
        .into_any_element()
    }

    /// The line under the title: format, counts, season (or year) and
    /// status.
    fn meta(d: &MediaDetails, cx: &gpui::App) -> SharedString {
        let m = &d.card.media;
        let mut parts: Vec<String> = Vec::new();
        if let Some(f) = d.card.format {
            parts.push(cx.t(details::format_label(f)).to_string());
        }
        let count = |id: &str, n: u32| {
            let mut args = FluentArgs::new();
            args.set("count", n);
            cx.t_args(id, &args).to_string()
        };
        match m.kind {
            RemoteKind::Anime => parts.extend(m.episodes.map(|n| count("meta-episodes", n))),
            RemoteKind::Manga => {
                parts.extend(m.volumes.map(|n| count("meta-volumes", n)));
                parts.extend(m.chapters.map(|n| count("meta-chapters", n)));
            }
        }
        match (d.card.season, d.card.season_year) {
            (Some(season), Some(year)) => parts.push(
                super::discover::season_label(tracker::SeasonYear { season, year }, cx).to_string(),
            ),
            _ => parts.extend(m.start_year.map(|y| y.to_string())),
        }
        if let Some(status) = d.card.status {
            parts.push(cx.t(release_label(status)).to_string());
        }
        parts.join(" · ").into()
    }

    /// The page's frame in `cb`: the banner with the back button, the
    /// cover beside `info`, then the body: `main`'s sections in a column,
    /// and `side`, when there is one, as a panel beside them (under them
    /// in a narrow page box). Every state of the page uses it, so nothing
    /// jumps when the work arrives.
    fn frame(
        &self,
        cb: ContentBox,
        top: Top,
        main: Vec<AnyElement>,
        side: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Top {
            banner,
            cover,
            info,
            tabs,
        } = top;
        let theme = Theme::get(cx).clone();
        let header = Header::at(cb.width, &theme);
        let back = self.back_button(cx);
        let body = body(cb.width, main, side, cx);
        let content = div()
            .id("remote-work")
            .debug_selector(|| "remote-work".into())
            .size_full()
            .overflow_y_scroll()
            // Only up and down: a sideways swipe over a row of cards
            // scrolls the row, never the page.
            .restrict_scroll_to_axis()
            .track_scroll(self.scroll.handle())
            .flex()
            .flex_col()
            // No top padding: the banner starts at the top of the screen.
            .pb(theme.layout.page_bottom)
            .child(work_header::banner_band(banner, back, cb, cx))
            .child(page_row(cb, work_header::top(header, cover, info, cx)))
            .children(tabs.map(|tabs| page_row(cb, tabs)))
            .child(page_row(cb, body));
        div()
            .size_full()
            .child(
                self.tracked
                    .nav()
                    .page_bar(smooth_scroll(&self.scroll, content)),
            )
            .into_any_element()
    }

    /// The header's details while the work loads or when it failed: grey
    /// bars where the title and its line go, then `message`, if any.
    fn placeholder_info(message: Option<AnyElement>, cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        let h = theme.text.display;
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::skeleton_bar(px(160.0), px(14.0), cx))
            .child(work_header::skeleton_bar(px(420.0), h, cx))
            .child(work_header::skeleton_bar(px(260.0), px(14.0), cx))
            .children(message)
            .into_any_element()
    }

    fn cover_placeholder(cx: &App) -> AnyElement {
        let theme = Theme::get(cx);
        div()
            .size_full()
            .rounded(theme.radii.md)
            .bg(theme.colors.surface)
            .into_any_element()
    }

    fn message(failure: Failure, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let retry = (failure == Failure::Offline).then(|| {
            primary_button(
                "remote-work-retry",
                cx.t("remote-work-retry"),
                cx,
                cx.listener(|this, _, _, cx| {
                    this.tracked.load(cx);
                    cx.notify();
                }),
            )
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(theme.spacing.lg)
            .child(
                div()
                    .debug_selector(move || format!("remote-work-{failure:?}"))
                    .child(muted(cx.t(failure.message()), cx)),
            )
            .children(retry)
            .into_any_element()
    }

    /// The header's details: kind, format, counts and season; the title
    /// and the other titles; the list status; and the synopsis.
    fn info(
        d: &MediaDetails,
        title: String,
        language: TitleLanguage,
        header: Header,
        synopsis: Option<AnyElement>,
        lists: Lists,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let tab = convert::remote_tab(d.card.media.kind);
        let others = d
            .card
            .media
            .title
            .others_in(language)
            .collect::<Vec<_>>()
            .join(" · ");
        let listed = lists.entry.is_some();
        let shown_title = title.clone();
        let mut controls = Some(lists.controls);
        let status = if listed {
            div()
                .debug_selector(|| "remote-work-status".into())
                .w_full()
                .children(controls.take())
                .into_any_element()
        } else {
            div()
                .debug_selector(|| "remote-work-not-listed".into())
                .h(px(24.0))
                .px(theme.spacing.sm)
                .flex()
                .items_center()
                .rounded(theme.radii.pill)
                .border_1()
                .border_color(c.border_strong)
                .text_size(theme.text.small)
                .font_weight(theme.weights.bold)
                .text_color(c.text_sub)
                .child(cx.t("remote-work-not-in-lists"))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(work_header::kind_line(
                kind_badge(tab, cx),
                Self::meta(d, cx),
                cx,
            ))
            .child({
                // The title as drawn, for the title-language tests.
                let shown = title.clone();
                div()
                    .debug_selector(move || format!("remote-work-title:{shown}"))
                    .child(
                        work_header::title(title.into(), header.title, cx)
                            .debug_selector(|| "remote-work-title".into()),
                    )
            })
            .when(!others.is_empty(), |el| {
                el.child(
                    div()
                        .debug_selector(|| "remote-work-other-titles".into())
                        .text_size(theme.text.caption)
                        .text_color(c.text_muted)
                        .child(others),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.spacing.sm)
                    .child(status)
                    .when(!listed, |row| row.children(lists.add).children(controls)),
            )
            .when_some(lists.note, ParentElement::child)
            .when_some(lists.refusal, ParentElement::child)
            .child(Self::find_button(d, shown_title, &lists.find_focus, cx))
            .children(synopsis)
            .into_any_element()
    }

    /// "Find volumes" for a manga, "Find episodes" for an anime: the
    /// work's titles, and its entry.
    fn find_button(
        d: &MediaDetails,
        title: String,
        focus: &gpui::FocusHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let titles = crate::services::match_titles::MatchTitles::of(&d.card.media);
        let remote = Some(RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        });
        let button = match d.card.media.kind {
            RemoteKind::Manga => {
                let open = super::find_volumes::OpenFindVolumes {
                    title,
                    titles,
                    local: None,
                    remote,
                    from: Some(focus.clone()),
                };
                action_button(
                    "remote-work-find",
                    cx.t("work-find-volumes"),
                    ButtonKind::Secondary,
                    cx,
                )
                .debug_selector(|| "work-find-volumes".into())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(open.clone())))
            }
            RemoteKind::Anime => {
                let open = super::find_episodes::OpenFindEpisodes {
                    title,
                    titles,
                    local: None,
                    remote,
                    format: d.card.format,
                    episodes: d.card.media.episodes,
                    episode: None,
                    unsure: None,
                    auto: None,
                    from: Some(focus.clone()),
                };
                action_button(
                    "remote-work-find-episodes",
                    cx.t("work-find-episodes"),
                    ButtonKind::Secondary,
                    cx,
                )
                .debug_selector(|| "work-find-episodes".into())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(open.clone())))
            }
        };
        div()
            .flex()
            .child(button.track_focus(focus))
            .into_any_element()
    }

    /// The add action for a work not in the lists: "Add to Planning" and
    /// the menu of other statuses, or, when it cannot be added now, the
    /// button disabled and why. `None` when there is nothing to offer.
    fn add_action(&self, d: &MediaDetails, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::get(cx).clone();
        let label = cx.t("remote-work-add-planning");
        match self.services.read(cx).can_add(&d.card.media) {
            Ok(_) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.spacing.md)
                    .child(primary_button(
                        "remote-work-add-planning",
                        label,
                        cx,
                        cx.listener(|this, _, _, cx| this.add(ListStatus::Planning, cx)),
                    ))
                    .child(self.add_as.clone())
                    .into_any_element(),
            ),
            Err(AddBlocked::Unavailable | AddBlocked::Hidden) => None,
            Err(blocked @ (AddBlocked::SignedOut | AddBlocked::Unconfirmed)) => {
                let reason = cx.t(match blocked {
                    AddBlocked::Unconfirmed => "remote-work-add-unconfirmed",
                    _ => "remote-work-add-signed-out",
                });
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme.spacing.md)
                        .child(Self::disabled_button(label, &theme))
                        .child(
                            div()
                                .debug_selector(|| "remote-work-add-reason".into())
                                .child(muted(reason, cx)),
                        )
                        .into_any_element(),
                )
            }
        }
    }

    /// "Add to Planning" as it looks when it cannot be used: the outline
    /// at half strength, with no hover, no click and no tab stop.
    fn disabled_button(label: SharedString, theme: &Theme) -> AnyElement {
        let c = theme.colors;
        div()
            .debug_selector(|| "remote-work-add-disabled".into())
            .h(theme.layout.control)
            .flex_none()
            .px(theme.spacing.lg)
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(c.border_strong)
            .text_size(theme.text.body)
            .line_height(gpui::relative(theme.line.control))
            .whitespace_nowrap()
            .text_color(c.text)
            .opacity(0.5)
            .child(label)
            .into_any_element()
    }

    /// Forgets why the last add of the open work did not happen: the user
    /// dismissed it, or left the work.
    fn dismiss_note(&self, cx: &mut Context<Self>) {
        let PageState::Ready(d) = self.tracked.state() else {
            return;
        };
        let key = RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        };
        self.services
            .update(cx, |s, cx| s.dismiss_add_failure(key, cx));
    }

    /// Why the last add of the work did not happen, if it did not, with
    /// a button to dismiss it. It stays until dismissed or the user
    /// leaves the work, even if the work is in the lists again.
    fn add_note(&self, d: &MediaDetails, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        };
        let failure = self.services.read(cx).add_failure(key)?;
        let message = match failure {
            AddFailure::Refused => "remote-work-add-refused",
            AddFailure::SignedOut => "remote-work-add-signed-out",
            AddFailure::Hidden => "remote-work-add-hidden",
            AddFailure::Failed => "remote-work-add-failed",
        };
        let theme = Theme::get(cx).clone();
        let dismiss = action_button(
            "remote-work-add-dismiss",
            cx.t("notice-dismiss"),
            ButtonKind::Ghost,
            cx,
        )
        .debug_selector(|| "remote-work-add-dismiss".into())
        .on_click(cx.listener(|this, _, _, cx| this.dismiss_note(cx)));
        Some(
            div()
                .debug_selector(move || format!("remote-work-add-failure:{failure:?}"))
                .flex()
                .items_center()
                .gap(theme.spacing.sm)
                .child(
                    div()
                        .text_size(theme.text.small)
                        .text_color(theme.colors.error)
                        .child(cx.t(message)),
                )
                .child(dismiss)
                .into_any_element(),
        )
    }

    /// The page for `d` in `cb`.
    fn ready(
        &self,
        cb: ContentBox,
        d: &MediaDetails,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let header = Header::at(cb.width, &theme);
        let language = self.services.read(cx).title_language();
        let title = d
            .card
            .media
            .title
            .preferred_in(language)
            .unwrap_or("?")
            .to_owned();
        let cover_url = covers::best(&d.card.cover);
        let banner = banner_art(&title, d, &self.images, work_header::banner_corners(), cx);
        let cover_art = cover::art(
            &title,
            source(cover_url.as_ref()),
            &self.images,
            true,
            theme.radii.md,
            cx,
        );
        let synopsis = d.synopsis.as_deref().map(|text| {
            let width = details::synopsis_width(cb.width, header);
            details::synopsis(text, width, &self.tracked, window, cx)
        });
        let entry = self.entry(d, cx);
        let key = RemoteKey {
            kind: d.card.media.kind,
            id: d.card.media.id,
        };
        let data = entry_host::header_data(
            self.services.read(cx),
            key,
            Some(&d.card.media),
            entry.as_ref(),
            d.favourite,
            header.info_width(cb.width),
        );
        // The services may show the entry gone (a removal waits) while
        // the page read still has it.
        let entry = entry.filter(|_| data.entry.is_some());
        self.entry_header.update(cx, |h, cx| h.set(data, cx));
        let lists = Lists {
            add: if entry.is_none() {
                self.add_action(d, cx)
            } else {
                None
            },
            note: self.add_note(d, cx),
            entry,
            controls: self.entry_header.clone().into_any_element(),
            refusal: entry_host::refusal_line(&self.services, key, cx),
            find_focus: self.find_focus.clone(),
        };
        let info = Self::info(d, title, language, header, synopsis, lists, cx);
        let t = &self.tracked;
        let tabs = details::tabs(t.tab(), d.card.media.kind, cx);
        let none = Sections::default();
        let sections = t.sections().unwrap_or(&none);
        let m = Main {
            details: d,
            sections,
            width: details::main_width(cb.width, &theme),
            now: t.now(),
            images: &self.images,
            scroll: self.scroll.handle(),
            reveal: t.reveal(),
            language: self.services.read(cx).title_language(),
            tracked: t,
        };
        let main: Vec<AnyElement> = match t.tab() {
            Tab::Overview => details::overview(&m, cx),
            Tab::Episodes => vec![details::episodes_tab(&m, window.viewport_size().height, cx)],
            tab @ (Tab::Characters | Tab::Staff) => vec![details::credits_tab(&m, tab, cx)],
        };
        let side = details::side_panel(d, sections, t.spoilers(), cx);
        self.frame(
            cb,
            Top {
                banner,
                cover: cover_art,
                info,
                tabs: Some(tabs),
            },
            main,
            Some(side),
            cx,
        )
    }
    /// The page laid out in `area`, the width the screen really has.
    fn page(&self, area: Pixels, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::get(cx).clone();
        let cb = ContentBox::in_window(area, window, &theme);
        match self.tracked.state() {
            PageState::Ready(d) => self.ready(cb, d, window, cx),
            PageState::Failed(f) => {
                let message = Self::message(*f, cx);
                let info = Self::placeholder_info(Some(message), cx);
                let cover = Self::cover_placeholder(cx);
                self.frame(
                    cb,
                    Top {
                        banner: div().into_any_element(),
                        cover,
                        info,
                        tabs: None,
                    },
                    Vec::new(),
                    None,
                    cx,
                )
            }
            PageState::Idle | PageState::Loading => {
                let loading = div()
                    .debug_selector(|| "remote-work-loading".into())
                    .child(muted(cx.t("remote-work-loading"), cx))
                    .into_any_element();
                let info = Self::placeholder_info(Some(loading), cx);
                let cover = Self::cover_placeholder(cx);
                self.frame(
                    cb,
                    Top {
                        banner: div().into_any_element(),
                        cover,
                        info,
                        tabs: None,
                    },
                    Vec::new(),
                    None,
                    cx,
                )
            }
        }
    }
}

/// The header's line about the lists: the work's entry, or the add
/// action and why the last add did not happen.
struct Lists {
    entry: Option<ListEntry>,
    add: Option<AnyElement>,
    note: Option<AnyElement>,
    /// The entry's controls; for a work not in the lists, the heart.
    controls: AnyElement,
    /// Why the last edit did not stay.
    refusal: Option<AnyElement>,
    /// What "Find volumes" tracks, to take focus back.
    find_focus: gpui::FocusHandle,
}

/// What the header shows: the banner's art, the cover and the details.
struct Top {
    banner: AnyElement,
    cover: AnyElement,
    info: AnyElement,
    /// The tabs row, once the work is shown.
    tabs: Option<AnyElement>,
}

/// The side panel's width, when the page has one beside its sections.
pub(super) const SIDE_PANEL: f32 = 260.0;

/// The narrowest page box that keeps the side panel beside the sections.
pub(super) const SIDE_BESIDE_FROM: f32 = 900.0;

/// The page's body in a page box `width` wide: `main`'s sections in a
/// column, and `side`, when there is one, as a panel on their left, as
/// the prototype's facts panel; below [`SIDE_BESIDE_FROM`] it goes under
/// them, so the sections come first.
pub(super) fn body(
    width: Pixels,
    main: Vec<AnyElement>,
    side: Option<AnyElement>,
    cx: &App,
) -> gpui::Div {
    let theme = Theme::get(cx);
    let beside = width >= px(SIDE_BESIDE_FROM);
    let gap = theme.layout.section_gap;
    let main = div()
        .debug_selector(|| "remote-work-main".into())
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(gap)
        .children(main);
    let side = side.map(|side| {
        div()
            .debug_selector(|| "remote-work-side".into())
            .flex_none()
            .when(beside, |d| d.w(px(SIDE_PANEL)))
            .child(side)
    });
    let row = div()
        .debug_selector(|| "remote-work-body".into())
        .mt(gap)
        .flex()
        .gap(gap);
    if beside {
        row.children(side).child(main)
    } else {
        row.flex_col().child(main).children(side)
    }
}

/// The banner of a work's page, filling its parent: the tracker's banner,
/// else its cover as a blurred backdrop when there is no banner or it
/// does not load, else generated art, its corners rounded as `corners`.
/// See [`cover::banner_wash`].
pub(super) fn banner_art<V: 'static>(
    title: &str,
    d: &MediaDetails,
    images: &Entity<ImageCache>,
    corners: gpui::Corners<Pixels>,
    cx: &mut Context<V>,
) -> gpui::AnyElement {
    let cover_url = covers::best(&d.card.cover);
    let covers: Vec<cover::Art<'_>> = cover_url.iter().map(cover::Art::Remote).collect();
    // The page draws its own cover beside the banner: the wash alone.
    cover::banner_wash(title, d.banner.as_ref(), &covers, images, corners, cx).art
}

fn source(url: Option<&tracker::ImageUrl>) -> cover::Art<'_> {
    url.map_or(cover::Art::Generated, cover::Art::Remote)
}

/// The label of a release status.
pub(super) fn release_label(status: ReleaseStatus) -> &'static str {
    match status {
        ReleaseStatus::Finished => "release-finished",
        ReleaseStatus::Releasing => "release-releasing",
        ReleaseStatus::NotYetReleased => "release-upcoming",
        ReleaseStatus::Cancelled => "release-cancelled",
        ReleaseStatus::Hiatus => "release-hiatus",
    }
}

impl Render for RemoteWorkView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Laid out in the width the screen really has: the window less the
        // sidebar and any docked reader.
        let view = cx.entity();
        layout::measured(move |size, window, cx| {
            view.update(cx, |this, cx| this.page(size.width, window, cx))
        })
    }
}

#[cfg(test)]
#[path = "remote_work_add_tests.rs"]
mod add_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::TestAppContext;
    use tracker::MediaKind;

    use super::*;
    use crate::services::{
        catalog::{
            Catalog, Job, Runner, inline_runner,
            tests::{catalog, session},
        },
        fake_catalog::{self, CatalogFake},
        session::SharedSession,
        sync::SyncStatus,
        worker::Event,
    };

    fn page(fake: &Arc<CatalogFake>, cx: &mut TestAppContext) -> Entity<RemoteWorkView> {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let c = catalog(fake, Some(session(None)));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        cx.new(|cx| RemoteWorkView::new(services, images, cx))
    }

    /// A page over a catalogue whose session the test changes, running
    /// reads on `runner`.
    fn page_in(
        fake: &Arc<CatalogFake>,
        shared: &SharedSession,
        runner: Runner,
        cx: &mut TestAppContext,
    ) -> (Entity<RemoteWorkView>, Entity<Services>) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let c = Arc::new(Catalog::new(
            fake.clone(),
            shared.clone(),
            runner,
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let s = services.clone();
        (cx.new(|cx| RemoteWorkView::new(s, images, cx)), services)
    }

    #[gpui::test]
    fn a_page_read_under_one_session_is_read_again_under_another(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 9, "Night Garden", true);
        let shared = SharedSession::default();
        shared.set(Some(session(Some(true))));
        let (view, services) = page_in(&fake, &shared, inline_runner(), cx);
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
        // Signed out: the status change makes the page read again.
        shared.set(None);
        services.update(cx, |s, cx| {
            s.apply(Event::Status(SyncStatus::default()), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Failed(Failure::Hidden)
        );
        assert_eq!(fake.count("details"), 2);
        // Signed in again: opening it reads it again.
        shared.set(Some(session(Some(true))));
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
        assert_eq!(fake.count("details"), 3);
        // Opening it again under the same session does not ask again...
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(fake.count("details"), 3);
        // ...but under another one it does, even before a status change.
        shared.set(None);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Hidden));
        assert_eq!(fake.count("details"), 4);
    }

    #[gpui::test]
    fn the_page_reads_on_the_catalogue_runner(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let jobs: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
        let q = jobs.clone();
        let runner: Runner = Arc::new(move |job| q.lock().unwrap().push(job));
        let (view, _) = page_in(&fake, &SharedSession::default(), runner, cx);
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        assert_eq!(fake.count("details"), 0, "not on GPUI's pool");
        let queued = std::mem::take(&mut *jobs.lock().unwrap());
        assert_eq!(queued.len(), 1);
        for job in queued {
            job();
        }
        cx.run_until_parked();
        assert!(matches!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Ready(_)
        ));
    }

    #[gpui::test]
    fn a_read_the_runner_drops_ends_as_a_failure(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let runner: Runner = Arc::new(drop);
        let (view, _) = page_in(&fake, &SharedSession::default(), runner, cx);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Other));
    }

    fn open(view: &Entity<RemoteWorkView>, key: RemoteKey, cx: &mut TestAppContext) -> PageState {
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Loading
        );
        cx.run_until_parked();
        view.read_with(cx, |v, _| v.state().clone())
    }

    #[gpui::test]
    fn the_page_shows_what_the_tracker_says(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let view = page(&fake, cx);
        let PageState::Ready(d) = open(&view, key, cx) else {
            panic!("not shown");
        };
        assert_eq!(d.card.media.title.preferred(), Some("Ember Library"));
        assert_eq!(d.synopsis.as_deref(), Some("The story of Ember Library."));
        let meta = cx.update(|cx| RemoteWorkView::meta(&d, cx));
        assert_eq!(meta, "40 chapters · 2031 · Releasing");
        // Opening it again does not ask again.
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(fake.count("details"), 1);
    }

    #[gpui::test]
    fn an_adult_work_is_hidden_with_a_neutral_message(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 9, "Night Garden", true);
        let view = page(&fake, cx);
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Hidden));
        let text = cx.update(|cx| cx.t(Failure::Hidden.message()).to_string());
        assert!(!text.to_lowercase().contains("adult"), "{text}");
    }

    #[gpui::test]
    fn errors_say_what_happened_and_offline_can_be_retried(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
        let view = page(&fake, cx);
        let missing = RemoteKey {
            kind: MediaKind::Anime,
            id: tracker::RemoteId(404),
        };
        assert_eq!(
            open(&view, missing, cx),
            PageState::Failed(Failure::NotFound)
        );
        // Opened again without asking again: the tracker has no such work.
        let reopen = |key, cx: &mut TestAppContext| {
            view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
            cx.run_until_parked();
            view.read_with(cx, |v, _| v.state().clone())
        };
        assert_eq!(reopen(missing, cx), PageState::Failed(Failure::NotFound));
        assert_eq!(fake.count("details"), 1);
        view.update(cx, |v, _| v.set_now(1_000));
        fake.fail_next(Error::Transport("offline".into()));
        assert_eq!(open(&view, key, cx), PageState::Failed(Failure::Offline));
        // Opening the same work again tries again, once a while passed.
        assert_eq!(reopen(key, cx), PageState::Failed(Failure::Offline));
        assert_eq!(fake.count("details"), 2);
        view.update(cx, |v, _| v.set_now(1_031));
        assert!(matches!(open(&view, key, cx), PageState::Ready(_)));
    }

    #[gpui::test]
    fn without_a_tracker_the_page_says_so(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| RemoteWorkView::new(services, images, cx));
        let key = RemoteKey {
            kind: MediaKind::Anime,
            id: tracker::RemoteId(1),
        };
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        assert_eq!(
            view.read_with(cx, |v, _| v.state().clone()),
            PageState::Failed(Failure::Unavailable)
        );
    }

    #[gpui::test]
    fn the_wheel_scrolls_the_page_smoothly(cx: &mut TestAppContext) {
        crate::ui::library::tests::init(cx);
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let services = cx.new(|_| Services::detached());
        let c = catalog(&fake, Some(session(None)));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (view, cx) = cx.add_window_view(|_, cx| RemoteWorkView::new(services, images, cx));
        view.update(cx, |v, cx| v.open(key, "Home".into(), cx));
        cx.run_until_parked();
        // A synopsis longer than the window.
        view.update(cx, |v, cx| {
            let PageState::Ready(d) = v.tracked.state_mut() else {
                panic!("not shown");
            };
            d.synopsis = Some("A long synopsis. ".repeat(600));
            v.tracked.open_synopsis();
            cx.notify();
        });
        let scroll = view.read_with(cx, |v, _| v.scroll.clone());
        crate::scroll::testing::assert_wheel_is_eased(
            cx,
            &scroll,
            gpui::point(px(400.0), px(300.0)),
        );
    }

    /// Fails the banner, and serves a cover for anything else.
    struct NoBanner(std::sync::Mutex<Vec<tracker::ImageUrl>>);

    impl crate::services::covers::CoverFetch for NoBanner {
        fn fetch(&self, url: &tracker::ImageUrl) -> Result<Vec<u8>, String> {
            self.0.lock().unwrap().push(url.clone());
            if url.path().contains("banner") {
                Err("the image server answered 404".into())
            } else {
                Ok(crate::images::decode::tests::png(60, 90))
            }
        }
    }

    struct Probe;

    #[gpui::test]
    fn a_banner_that_fails_to_download_gives_way_to_the_cover(cx: &mut TestAppContext) {
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Anime, 3, "Kite Season", false);
        let view = page(&fake, cx);
        let PageState::Ready(mut d) = open(&view, key, cx) else {
            panic!("not shown");
        };
        let banner = tracker::ImageUrl::parse(
            &format!("https://{}/banner/3.png", fake_catalog::IMAGE_HOST),
            &[fake_catalog::IMAGE_HOST],
        )
        .unwrap();
        d.banner = Some(banner.clone());
        let fetch = Arc::new(NoBanner(std::sync::Mutex::default()));
        let global: Arc<dyn crate::services::covers::CoverFetch> = fetch.clone();
        cx.update(|cx| cx.set_global(crate::services::covers::Covers::with(global)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let probe = cx.new(|_| Probe);
        // Only the banner is drawn: the banner fails, then the cover loads.
        for _ in 0..3 {
            probe.update(cx, |_, cx| {
                banner_art("Kite Season", &d, &images, px(0.0).into(), cx);
            });
            cx.run_until_parked();
        }
        let asked = fetch.0.lock().unwrap().clone();
        assert_eq!(asked[0], banner, "the banner first");
        assert!(
            asked
                .iter()
                .any(|u| Some(u) == covers::best(&d.card.cover).as_ref()),
            "{asked:?}"
        );
        assert!(
            images.read_with(cx, |c, _| c.used_bytes()) > 0,
            "the cover is drawn"
        );
    }

    /// A page over a fake catalogue beside a sidebar, in a window `w` ×
    /// `h`, its work open (or loading, without `run`). Returns the
    /// screen's edges.
    fn framed(
        cx: &mut TestAppContext,
        w: f32,
        h: f32,
        run: bool,
    ) -> (
        Entity<RemoteWorkView>,
        gpui::Pixels,
        gpui::Pixels,
        &mut gpui::VisualTestContext,
    ) {
        use crate::ui::layout::testing::Beside;
        crate::ui::library::tests::init(cx);
        let fake = fake_catalog::shared();
        let key = fake.put_work(MediaKind::Manga, 8, "Ember Library", false);
        let services = cx.new(|_| Services::detached());
        let runner: Runner = if run {
            inline_runner()
        } else {
            // Held, never run: the page stays loading.
            let held: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
            Arc::new(move |job| held.lock().unwrap().push(job))
        };
        let c = Arc::new(Catalog::new(
            fake.clone(),
            SharedSession::default(),
            runner,
            Arc::new(|| {}),
        ));
        services.update(cx, |s, _| s.set_catalog(c));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let view = cx.new(|cx| RemoteWorkView::new(services, images, cx));
        let theme = Theme::shelf_dark("sans-serif".into());
        let left = crate::ui::sidebar::width_at(px(w), &theme);
        let screen = view.clone();
        let (_, cx) = cx.add_window_view(move |_, _| Beside {
            left,
            right: px(0.0),
            screen: screen.into(),
        });
        cx.simulate_resize(gpui::size(px(w), px(h)));
        view.update(cx, |v, cx| v.open(key, "Discover".into(), cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (view, left, px(w), cx)
    }

    fn inside(
        cx: &mut gpui::VisualTestContext,
        outer: gpui::Bounds<Pixels>,
        selectors: &[&'static str],
    ) {
        for &selector in selectors {
            let b = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"));
            assert!(
                b.left() >= outer.left() - px(0.5) && b.right() <= outer.right() + px(0.5),
                "{selector}: {b:?} outside {outer:?}"
            );
        }
    }

    #[gpui::test]
    fn on_a_wide_window_the_page_is_centred_in_the_content_box(cx: &mut TestAppContext) {
        let (view, left, right, cx) = framed(cx, 2560.0, 1440.0, true);
        // A synopsis long enough to run past its cap.
        view.update(cx, |v, cx| {
            if let PageState::Ready(d) = v.tracked.state_mut() {
                d.synopsis = Some("A long synopsis. ".repeat(80));
            }
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        // The banner runs edge to edge of the screen, from its top.
        let banner = cx.debug_bounds("work-banner").expect("the banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?} {left:?}..{right:?}"
        );
        let screen = cx.debug_bounds("remote-work").expect("the page");
        assert_eq!(banner.top(), screen.top());
        // The box: 1500 wide, the same margin each side of it.
        let page = cx.debug_bounds("work-top").expect("the header");
        assert!((page.size.width - px(1500.0)).abs() < px(1.0), "{page:?}");
        let margins = (page.left() - left, right - page.right());
        assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
        let back = cx.debug_bounds("work-back").expect("the way back");
        assert!((back.left() - page.left()).abs() <= px(0.5), "{back:?}");
        inside(
            cx,
            page,
            &["work-info", "remote-work-body", "remote-work-synopsis"],
        );
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!(
            (text.size.width - px(details::SYNOPSIS_MAX)).abs() <= px(0.5),
            "{text:?}"
        );
    }

    /// Sets the shown work's synopsis and draws the page again.
    fn set_synopsis(view: &Entity<RemoteWorkView>, text: &str, cx: &mut gpui::VisualTestContext) {
        view.update(cx, |v, cx| {
            if let PageState::Ready(d) = v.tracked.state_mut() {
                d.synopsis = Some(text.to_owned());
            }
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The longest run of words that wraps to `lines` lines at `width`.
    fn words_for(lines: usize, width: Pixels, cx: &mut gpui::VisualTestContext) -> String {
        cx.update(|window, cx| {
            let theme = Theme::get(cx).clone();
            let mut n = 1;
            while details::synopsis_lines(&"kite ".repeat(n + 1), width, window, &theme) <= lines {
                n += 1;
            }
            "kite ".repeat(n)
        })
    }

    #[gpui::test]
    fn read_more_shows_only_when_the_synopsis_runs_past_three_lines(cx: &mut TestAppContext) {
        let (view, _, _, cx) = framed(cx, 2560.0, 1440.0, true);
        assert!(
            cx.debug_bounds("remote-work-read-more").is_none(),
            "one line"
        );
        // Three full lines at 760 px: no more to read, however many
        // characters that is.
        let three = words_for(3, px(details::SYNOPSIS_MAX), cx);
        assert!(three.chars().count() > 240, "longer than a fixed count");
        set_synopsis(&view, &three, cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_none());
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!((text.size.width - px(details::SYNOPSIS_MAX)).abs() <= px(0.5));
        // A word more runs to a fourth line.
        set_synopsis(&view, &format!("{three}kite"), cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
    }

    #[gpui::test]
    fn the_synopsis_is_measured_again_in_another_font_or_size(cx: &mut TestAppContext) {
        let (view, _, _, cx) = framed(cx, 2560.0, 1440.0, true);
        let width = px(details::SYNOPSIS_MAX);
        let three = words_for(3, width, cx);
        set_synopsis(&view, &three, cx);
        let long = |theme: &Theme, cx: &mut gpui::VisualTestContext| {
            let (view, text, theme) = (view.clone(), three.clone(), theme.clone());
            cx.update(|window, cx| {
                view.read(cx)
                    .tracked
                    .synopsis_long(&text, width, window, &theme)
            })
        };
        let theme = cx.update(|_, cx| Theme::get(cx).clone());
        assert!(!long(&theme, cx), "three lines fit");
        let mut bigger = theme.clone();
        bigger.text.body = theme.text.body * 1.5;
        assert!(long(&bigger, cx), "a larger size runs past them");
    }

    #[gpui::test]
    fn a_narrow_page_cuts_short_what_fits_a_wide_one(cx: &mut TestAppContext) {
        let (view, _, _, cx) = framed(cx, 880.0, 600.0, true);
        let three = words_for(3, px(details::SYNOPSIS_MAX), cx);
        set_synopsis(&view, &three, cx);
        let text = cx.debug_bounds("remote-work-synopsis-text").expect("drawn");
        assert!(text.size.width < px(details::SYNOPSIS_MAX), "{text:?}");
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
        // Measured at the width it is really drawn.
        let fits = words_for(3, text.size.width, cx);
        set_synopsis(&view, &fits, cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_none());
        set_synopsis(&view, &format!("{fits}kite"), cx);
        assert!(cx.debug_bounds("remote-work-read-more").is_some());
    }

    #[gpui::test]
    fn at_the_minimum_window_nothing_runs_past_the_screen(cx: &mut TestAppContext) {
        let (_, left, right, cx) = framed(cx, 880.0, 600.0, true);
        let banner = cx.debug_bounds("work-banner").expect("the banner");
        assert!(
            (banner.left() - left).abs() <= px(1.0) && (banner.right() - right).abs() <= px(1.0),
            "{banner:?}"
        );
        let page = cx.debug_bounds("work-top").expect("the header");
        assert!(page.left() >= left && page.right() <= right, "{page:?}");
        inside(
            cx,
            page,
            &[
                "work-cover",
                "work-info",
                "remote-work-title",
                "remote-work-body",
                "work-back",
            ],
        );
    }

    #[gpui::test]
    fn while_loading_the_frame_is_already_in_place(cx: &mut TestAppContext) {
        let (_, _, _, cx) = framed(cx, 1280.0, 800.0, false);
        assert!(cx.debug_bounds("remote-work-loading").is_some());
        let back = cx.debug_bounds("work-back").expect("the way back");
        let banner = cx.debug_bounds("work-banner").expect("the banner's place");
        assert!(banner.contains(&back.origin), "{back:?} {banner:?}");
    }

    /// The body alone, `width` wide, with a section and a side panel.
    struct BodyProbe(Pixels);

    impl Render for BodyProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let section = div().h(px(400.0)).child("A section").into_any_element();
            let side = div().h(px(200.0)).child("Facts").into_any_element();
            div()
                .w(self.0)
                .child(body(self.0, vec![section], Some(side), cx))
        }
    }

    fn body_at(
        width: f32,
        cx: &mut TestAppContext,
    ) -> (gpui::Bounds<Pixels>, gpui::Bounds<Pixels>) {
        crate::ui::library::tests::init(cx);
        let (_, cx) = cx.add_window_view(move |_, _| BodyProbe(px(width)));
        cx.simulate_resize(gpui::size(px(width + 100.0), px(1200.0)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (
            cx.debug_bounds("remote-work-main").expect("the sections"),
            cx.debug_bounds("remote-work-side").expect("the side panel"),
        )
    }

    #[gpui::test]
    fn the_side_panel_sits_left_of_the_sections_in_a_wide_box(cx: &mut TestAppContext) {
        let (main, side) = body_at(1200.0, cx);
        assert_eq!(side.size.width, px(SIDE_PANEL));
        assert!(side.right() <= main.left(), "{side:?} {main:?}");
        assert_eq!(side.top(), main.top());
    }

    #[gpui::test]
    fn below_900_px_the_side_panel_goes_under_the_sections(cx: &mut TestAppContext) {
        let (main, side) = body_at(800.0, cx);
        assert!(side.top() >= main.bottom(), "{side:?} {main:?}");
        assert!(side.right() <= px(800.0) + px(0.5));
    }
}
