// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The activity indicator at the bottom of the sidebar, and its popover.
//!
//! It is quiet while all is well: a dim green dot, "Synced" and when.
//! Otherwise it shows the one state that matters most
//! ([`services::activity::summarize`](crate::services::activity::summarize)):
//! a failure the user must act on, offline, downloading, then syncing.
//! A click opens the "Activity" popover above it, with the tracker sync
//! card, the downloads and, while covers load, how many are left. In the narrow
//! sidebar only the 44 px mark shows, with a count badge, and the words
//! move to a tooltip.

use std::{
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluent_bundle::FluentArgs;
use gpui::{
    AnyView, App, AppContext as _, BoxShadow, Context, Entity, EventEmitter, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, Rgba,
    SharedString, StatefulInteractiveElement, Styled, Task, TimedTransformation, Transformation,
    Window, deferred, div, hsla, point, prelude::FluentBuilder as _, px, radians, relative, svg,
};

use super::{
    Navigate,
    icons::{Icon, icon},
};
use crate::{
    i18n::Translate,
    images::ImageCache,
    nav::Route,
    scroll::{SmoothScrollHandle, smooth_scroll},
    services::{
        Services,
        activity::{Activity, Download, Network, Problem},
        session::SessionState,
    },
    theme::Theme,
};

/// The popover's width.
const POPOVER_WIDTH: f32 = 340.0;
/// How often the "2 min ago" is brought up to date.
const TICK: Duration = Duration::from_secs(30);
/// One turn of the syncing spinner.
const SPIN: Duration = Duration::from_millis(900);
/// How long the covers row stays, full, after the last cover loaded.
const COVERS_GRACE: Duration = Duration::from_millis(400);

/// The popover's covers row: covers left, and how much of the batch is
/// done, from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoversRow {
    /// Covers and banners still loading.
    pub left: usize,
    /// The share of the batch done since the cache was last idle.
    pub done: f32,
}

/// What the indicator asks of the root and the download engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityEvent {
    /// Pause or resume the download with this id.
    ToggleDownload(u64),
    /// Show the waiting and refused changes: the settings' sync section.
    SeeChanges,
    /// Open the dialog of changes made on both sides (ADR 0016).
    ReviewConflicts,
}

/// Where a download row's cover comes from: the first page of a file,
/// the tracker's image ([`Services::download_cover`]).
type DownloadArt = (Option<std::path::PathBuf>, Option<tracker::ImageUrl>);

/// What a download row's cover is looked up by: the entry and the local
/// work it was picked for.
type DownloadPick = (Option<tracker::sync::WorkKey>, Option<domain::ids::WorkId>);

/// The download rows' covers held, with the picks they were looked up by.
type HeldArts = Option<(Vec<DownloadPick>, Rc<Vec<DownloadArt>>)>;

/// The indicator. The root view owns one and tells it the sidebar's
/// width each frame.
pub struct ActivityIndicator {
    services: Entity<Services>,
    images: Entity<ImageCache>,
    open: bool,
    narrow: bool,
    /// The pointer is over the chip: a press there toggles the popover,
    /// so the popover's "pressed outside" must not close it first.
    chip_hovered: bool,
    /// The chip's focus: a tab stop, opened with Enter or Space.
    focus: FocusHandle,
    /// The popover's body, which scrolls in a short window.
    scroll: SmoothScrollHandle,
    /// The cache's [`ImageCache::artwork_finished`] when it was last
    /// idle: what ended since then is the batch the covers row shows.
    covers_base: usize,
    /// A batch just ended: the row stays full a moment, so a pause
    /// between two bursts of covers does not make it flicker.
    covers_grace: Option<Task<()>>,
    /// The download rows' covers, for the picks they were looked up by:
    /// looked up again when the downloads or the library change, not on
    /// every frame.
    arts: std::cell::RefCell<HeldArts>,
    _tick: Task<()>,
}

impl EventEmitter<Navigate> for ActivityIndicator {}
impl EventEmitter<ActivityEvent> for ActivityIndicator {}

/// The words of a state: the chip's two lines, and the tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    /// The first line, e.g. "Synced".
    pub title: SharedString,
    /// The second line, e.g. "2 min ago".
    pub sub: SharedString,
}

impl Words {
    /// Both lines in one, for the narrow sidebar's tooltip.
    #[must_use]
    pub fn tooltip(&self) -> SharedString {
        format!("{} · {}", self.title, self.sub).into()
    }
}

/// What the popover's tracker card button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    SyncNow,
    TryAgain,
    SignIn,
    SignInAgain,
    OpenSettings,
    SeeChanges,
}

impl Action {
    const fn label(self) -> &'static str {
        match self {
            Self::SyncNow => "activity-sync-now",
            Self::TryAgain => "activity-try-again",
            Self::SignIn => "activity-sign-in",
            Self::SignInAgain => "activity-sign-in-again",
            Self::OpenSettings => "activity-open-settings",
            Self::SeeChanges => "activity-see-changes",
        }
    }
}

/// The popover's tracker card.
struct Card {
    tag: SharedString,
    tag_color: Rgba,
    line: SharedString,
    action: Option<Action>,
    /// "See changes", when changes wait.
    see_changes: bool,
}

/// Whether `session` has an account whose changes go out.
fn signed_in(session: &SessionState) -> bool {
    matches!(
        session,
        SessionState::SignedIn { .. } | SessionState::Unverified
    )
}

fn count(n: usize) -> FluentArgs<'static> {
    let mut args = FluentArgs::new();
    args.set("count", n);
    args
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
#[must_use]
pub fn ago(at: SystemTime, now: SystemTime, cx: &App) -> SharedString {
    let secs = now.duration_since(at).unwrap_or_default().as_secs();
    let n = |d: u64| usize::try_from(d).unwrap_or(usize::MAX);
    match secs {
        0..60 => cx.t("activity-ago-now"),
        60..3600 => cx.t_args("activity-ago-minutes", &count(n(secs / 60))),
        3600..86_400 => cx.t_args("activity-ago-hours", &count(n(secs / 3600))),
        _ => cx.t_args("activity-ago-days", &count(n(secs / 86_400))),
    }
}

/// A transfer rate: "4.1 MB/s", "820 KB/s".
#[must_use]
pub fn rate(bytes_per_second: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // Shown to one decimal.
    let b = bytes_per_second as f64;
    if b >= 1_000_000.0 {
        format!("{:.1} MB/s", b / 1_000_000.0)
    } else {
        format!("{} KB/s", bytes_per_second / 1000)
    }
}

/// The chip's words for `activity`.
#[must_use]
pub fn words(activity: &Activity, has_tracker: bool, now: SystemTime, cx: &App) -> Words {
    let (title, sub) = match *activity {
        Activity::Error(_) => (cx.t("activity-failed"), cx.t("activity-see-why")),
        Activity::Offline { pending: 0 } => {
            (cx.t("activity-offline"), cx.t("activity-nothing-waiting"))
        }
        Activity::Offline { pending } => (
            cx.t("activity-offline"),
            cx.t_args("activity-later", &count(pending)),
        ),
        Activity::Downloading {
            count: n,
            rate: r,
            left,
            ..
        } => {
            let sub = match left {
                Some(left) => {
                    let mut args = FluentArgs::new();
                    args.set("rate", rate(r));
                    args.set("minutes", left.as_secs().div_ceil(60).max(1));
                    cx.t_args("activity-download-left", &args)
                }
                None => rate(r).into(),
            };
            (cx.t_args("activity-downloading", &count(n)), sub)
        }
        Activity::Syncing { pending: 0, .. } => {
            (cx.t("activity-syncing"), cx.t("activity-reading-lists"))
        }
        Activity::Syncing { pending, .. } => (
            cx.t("activity-syncing"),
            cx.t_args("activity-to-tracker", &count(pending)),
        ),
        Activity::Idle {
            signed_in: false, ..
        } => (
            cx.t("activity-not-syncing"),
            cx.t(if has_tracker {
                "activity-signed-out"
            } else {
                "activity-no-tracker"
            }),
        ),
        Activity::Idle {
            last_ok: Some(at), ..
        } => (cx.t("activity-synced"), ago(at, now, cx)),
        Activity::Idle { last_ok: None, .. } => {
            (cx.t("activity-tracker"), cx.t("activity-not-synced-yet"))
        }
    };
    Words { title, sub }
}

/// The chip's look for a state: border, background, title colour and
/// whether the title is bold.
fn look(activity: &Activity, theme: &Theme) -> (Rgba, Rgba, Rgba, bool) {
    let c = theme.colors;
    let clear = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    match activity {
        Activity::Idle { .. } => (clear, clear, c.text_sub, false),
        Activity::Syncing { .. } | Activity::Downloading { .. } => {
            (c.border, c.surface_low, c.text, true)
        }
        Activity::Offline { .. } => (c.offline_border, c.offline_fill, c.warning, true),
        Activity::Error(_) => (c.error_border, c.error_fill, c.error, true),
    }
}

/// A ring of radius `r` in a 24 grid, as an SVG mask; `done` from 0 to 1
/// draws only that much of it, clockwise from the top. GPUI tints it.
fn ring(r: f32, width: f32, done: Option<f32>) -> Vec<u8> {
    let dash = done.map_or_else(String::new, |done| {
        let length = std::f32::consts::TAU * r;
        // Whole percents: one cached drawing per step.
        let left = length * (1.0 - (done.clamp(0.0, 1.0) * 100.0).round() / 100.0);
        format!(
            r#" stroke-linecap="round" stroke-dasharray="{length:.2}" stroke-dashoffset="{left:.2}" transform="rotate(-90 12 12)""#
        )
    });
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><circle cx="12" cy="12" r="{r}" stroke="black" stroke-width="{width}"{dash}/></svg>"#
    )
    .into_bytes()
}

/// The spinner's moving arc: half the ring, from the top.
const ARC: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path d="M12 4a8 8 0 0 1 0 16" stroke="black" stroke-width="2.4" stroke-linecap="round"/></svg>"#;

/// A tooltip with one line of text.
pub struct TextTip(pub SharedString);

impl Render for TextTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        // A tooltip is drawn outside the window's root, so it does not
        // inherit the root's text style: without its own family it falls
        // back to GPUI's `.SystemUIFont`, which Linux does not have.
        div()
            .font_family(theme.font_family.clone())
            .px(theme.spacing.sm)
            .py(theme.spacing.xs)
            .rounded(theme.radii.sm)
            .border_1()
            .border_color(theme.colors.border_strong)
            .bg(theme.colors.surface)
            .text_size(theme.text.small)
            .text_color(theme.colors.text)
            .relative()
            .child(self.0.clone())
            .child(super::mini_player::over_video())
    }
}

/// A tooltip builder showing `text`.
pub fn tooltip(text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| TextTip(text.clone())).into()
}

impl ActivityIndicator {
    /// An indicator over `services`, counting the covers `images` loads.
    pub fn new(
        services: Entity<Services>,
        images: Entity<ImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&services, |this, _, changed, _| {
            if *changed == crate::services::Changed::Library {
                this.arts.get_mut().take();
            }
        })
        .detach();
        cx.observe(&images, |this, _, cx| {
            this.follow_covers(cx);
            if this.open {
                cx.notify();
            }
        })
        .detach();
        // Keeps "2 min ago" true. A redraw of one small view, no network.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            services,
            images,
            open: false,
            narrow: false,
            chip_hovered: false,
            focus: cx.focus_handle().tab_stop(true).tab_index(0),
            scroll: SmoothScrollHandle::new(),
            covers_base: 0,
            covers_grace: None,
            arts: std::cell::RefCell::new(None),
            _tick: tick,
        }
    }

    /// Follows the cache's covers: a batch starts once nothing was
    /// loading, and when it ends the row lingers for [`COVERS_GRACE`].
    /// Called on every notification of the cache: it notifies whenever a
    /// job ends, the only way the count reaches zero. Requests that start
    /// nothing do not notify, but [`Self::covers_row`] reads the count
    /// itself, and their batch is measured from the last idle all the
    /// same.
    fn follow_covers(&mut self, cx: &mut Context<Self>) {
        let images = self.images.read(cx);
        let (left, finished) = (images.artwork_loading(), images.artwork_finished());
        if left > 0 {
            self.covers_grace = None;
            return;
        }
        if finished > self.covers_base {
            self.covers_base = finished;
            self.covers_grace = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COVERS_GRACE).await;
                let _ = this.update(cx, |this, cx| {
                    this.covers_grace = None;
                    cx.notify();
                });
            }));
        }
    }

    /// The covers row now, or `None` when nothing loads. The bar is the
    /// covers done since the cache was last idle over those and the ones
    /// left, so it starts empty and only new requests take it back.
    #[must_use]
    pub fn covers_row(&self, cx: &App) -> Option<CoversRow> {
        let images = self.images.read(cx);
        let left = images.artwork_loading();
        if left == 0 {
            return self
                .covers_grace
                .is_some()
                .then_some(CoversRow { left: 0, done: 1.0 });
        }
        let done = images.artwork_finished().saturating_sub(self.covers_base);
        #[allow(clippy::cast_precision_loss)] // A few hundred at most.
        let share = done as f32 / (done + left) as f32;
        Some(CoversRow { left, done: share })
    }

    /// Draws the 68 px sidebar's mark (`true`) or the full chip.
    pub fn set_narrow(&mut self, narrow: bool) {
        self.narrow = narrow;
    }

    /// The chip's focus handle.
    #[must_use]
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Whether the popover is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens or closes the popover.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        cx.notify();
    }

    /// Closes the popover.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    /// The state shown now.
    #[must_use]
    pub fn activity(&self, cx: &App) -> Activity {
        self.services.read(cx).activity()
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::SyncNow => self.services.read(cx).sync_now(),
            Action::TryAgain => {
                let services = self.services.read(cx);
                // Signed out, a pass asks the tracker nothing: one small
                // read checks the connection instead.
                if signed_in(&services.status().session) {
                    services.sync_now();
                } else {
                    services.probe_network();
                }
            }
            Action::SeeChanges => {
                self.open = false;
                cx.emit(ActivityEvent::SeeChanges);
            }
            Action::SignIn | Action::SignInAgain => {
                self.open = false;
                cx.emit(Navigate(Route::Login));
            }
            Action::OpenSettings => {
                self.open = false;
                cx.emit(Navigate(Route::Settings));
            }
        }
        cx.notify();
    }

    /// The 20 px mark: a dot, the spinner or the progress ring.
    fn mark(activity: &Activity, theme: &Theme) -> gpui::Div {
        let c = theme.colors;
        let mark = div()
            .size(px(20.0))
            .flex_none()
            .relative()
            .flex()
            .items_center()
            .justify_center();
        match *activity {
            Activity::Idle { signed_in, .. } => mark.child(
                div()
                    .size(px(7.0))
                    .rounded_full()
                    .bg(if signed_in { c.success } else { c.text_muted })
                    .opacity(0.7),
            ),
            Activity::Offline { .. } => mark.child(
                div()
                    .size(px(9.0))
                    .rounded_full()
                    .border_2()
                    .border_color(c.warning),
            ),
            Activity::Error(_) => mark.child(div().size(px(8.0)).rounded_full().bg(c.error)),
            Activity::Syncing { .. } => mark
                .child(
                    svg()
                        .data(&ring(8.0, 2.4, None))
                        .absolute()
                        .size(px(18.0))
                        .text_color(c.border_strong),
                )
                .child(
                    svg()
                        .debug_selector(|| "activity-spinner".into())
                        .data(ARC.as_bytes())
                        .size(px(18.0))
                        .text_color(c.accent)
                        .with_timed_transformation(TimedTransformation::rotation(
                            SPIN,
                            Transformation::rotate(radians(0.0)),
                        )),
                ),
            Activity::Downloading { progress, .. } => mark
                .child(
                    svg()
                        .data(&ring(9.0, 2.6, None))
                        .absolute()
                        .size(px(20.0))
                        .text_color(c.border_strong),
                )
                .child(
                    svg()
                        .data(&ring(9.0, 2.6, Some(progress)))
                        .size(px(20.0))
                        .text_color(c.download),
                ),
        }
    }

    /// How many works wait for the user's choice.
    fn conflicts(&self, cx: &App) -> usize {
        self.services.read(cx).conflict_count()
    }

    /// `mark`, with a small accent dot at its corner while `conflicts`
    /// wait: calm, but there to be found.
    fn with_dot(mark: gpui::Div, conflicts: usize, theme: &Theme) -> gpui::Div {
        mark.when(conflicts > 0, |d| {
            d.child(
                div()
                    .debug_selector(|| "activity-needs-you-dot".into())
                    .absolute()
                    .top(px(-1.0))
                    .right(px(-1.0))
                    .size(px(7.0))
                    .rounded_full()
                    .bg(theme.colors.accent),
            )
        })
    }

    /// The popover's entry for works waiting for the user: one calm line
    /// that opens the dialog.
    fn needs_you(n: usize, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme.colors;
        div()
            .id("activity-needs-you")
            .debug_selector(|| "activity-needs-you".into())
            .mt(px(6.0))
            .px(theme.spacing.md)
            .py(px(10.0))
            .rounded(theme.radii.lg)
            .border_1()
            .border_color(c.border)
            .flex()
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface_low))
            .on_click(cx.listener(|this, _, _, cx| {
                this.open = false;
                cx.emit(ActivityEvent::ReviewConflicts);
                cx.notify();
            }))
            .child(div().size(px(7.0)).flex_none().rounded_full().bg(c.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .text_color(c.text)
                    .child(cx.t_args("activity-needs-you", &count(n))),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(c.text_sub)
                    .child(cx.t("activity-review")),
            )
    }

    /// The narrow mark's count.
    fn badge(n: usize, theme: &Theme) -> impl IntoElement {
        div()
            .debug_selector(|| "activity-badge".into())
            .absolute()
            .top(px(-4.0))
            .right(px(-6.0))
            .min_w(px(16.0))
            .h(px(16.0))
            .px(px(4.0))
            .rounded(px(8.0))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.colors.accent)
            .text_color(theme.colors.on_accent)
            .text_size(px(10.0))
            .font_weight(FontWeight::BOLD)
            .child(n.min(99).to_string())
    }

    fn chip(
        &self,
        activity: &Activity,
        words: &Words,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = Theme::get(cx).clone();
        let (border, bg, title_color, bold) = look(activity, &theme);
        let narrow = self.narrow;
        let base = div()
            .id("activity-chip")
            .debug_selector(move || {
                if narrow {
                    "activity-mark"
                } else {
                    "activity-chip"
                }
                .into()
            })
            .border_1()
            .border_color(border)
            .bg(bg)
            .rounded(theme.radii.lg)
            .cursor_pointer()
            .track_focus(&self.focus)
            .focus_visible({
                let ring = super::focus_ring(&theme);
                move |s| s.shadow(ring)
            })
            .on_hover(cx.listener(|this, hovered: &bool, _, _| this.chip_hovered = *hovered))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "enter" | "space" => this.toggle(cx),
                    "escape" if this.open => this.close(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                // Focus follows, so Escape closes what a click opened.
                window.focus(&this.focus, cx);
                this.toggle(cx);
            }));
        if self.narrow {
            let badge = activity.badge();
            return base
                .relative()
                .size(px(44.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(matches!(activity, Activity::Idle { .. }), |d| {
                    d.hover(move |s| s.bg(theme.colors.surface_low))
                })
                .tooltip(tooltip(words.tooltip()))
                .child(Self::with_dot(
                    Self::mark(activity, &theme),
                    if badge.is_some() {
                        0
                    } else {
                        self.conflicts(cx)
                    },
                    &theme,
                ))
                .when_some(badge, |d, n| d.child(Self::badge(n, &theme)));
        }
        base.w_full()
            .min_h(px(48.0))
            .px(theme.spacing.md)
            .py(px(6.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .when(matches!(activity, Activity::Idle { .. }), |d| {
                d.hover(move |s| s.bg(theme.colors.surface_low))
            })
            .child(Self::with_dot(
                Self::mark(activity, &theme),
                self.conflicts(cx),
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .line_height(relative(1.25))
                    .child(
                        div()
                            .debug_selector(|| "activity-title".into())
                            .text_size(px(12.5))
                            .text_color(title_color)
                            .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(words.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.colors.text_muted)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(words.sub.clone()),
                    ),
            )
    }

    /// The tracker card for `activity`.
    fn card(&self, activity: &Activity, now: SystemTime, cx: &App) -> Card {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let services = self.services.read(cx);
        let status = services.status();
        let sync = services.sync_activity();
        let pending = status.pending;
        let retry = sync.retry_at.map(|at| {
            let secs = at.duration_since(now).unwrap_or_default().as_secs();
            let minutes = usize::try_from(secs.div_ceil(60)).unwrap_or(usize::MAX);
            if minutes == 0 {
                cx.t("activity-retry-soon")
            } else {
                cx.t_args("activity-retry-in", &count(minutes))
            }
        });
        let with_retry = |line: SharedString| match &retry {
            Some(r) => format!("{line} {r}").into(),
            None => line,
        };
        match *activity {
            Activity::Error(Problem::SignInExpired) => Card {
                tag: cx.t("activity-tag-failed"),
                tag_color: c.error,
                line: cx.t_args("activity-line-expired", &count(pending)),
                action: Some(Action::SignInAgain),
                see_changes: false,
            },
            Activity::Error(Problem::Refused(n)) => Card {
                tag: cx.t("activity-tag-failed"),
                tag_color: c.error,
                line: cx.t_args("activity-line-refused", &count(n)),
                action: Some(Action::OpenSettings),
                see_changes: false,
            },
            Activity::Offline { .. } => Card {
                tag: cx.t_args("activity-tag-waiting", &count(pending)),
                tag_color: c.warning,
                line: cx.t("activity-line-offline"),
                action: Some(Action::TryAgain),
                see_changes: pending > 0,
            },
            Activity::Syncing { running: true, .. } => Card {
                tag: if pending > 0 {
                    cx.t_args("activity-tag-sending", &count(pending))
                } else {
                    cx.t("activity-syncing")
                },
                tag_color: c.accent_hover,
                line: if pending > 0 {
                    cx.t_args("activity-line-sending", &count(pending))
                } else {
                    cx.t("activity-line-reading")
                },
                action: Some(Action::SyncNow),
                see_changes: pending > 0,
            },
            Activity::Syncing { running: false, .. } => Card {
                tag: cx.t_args("activity-tag-waiting", &count(pending)),
                tag_color: c.accent_hover,
                line: with_retry(match &status.last_error {
                    Some(e) => {
                        let mut args = FluentArgs::new();
                        args.set("detail", e.clone());
                        cx.t_args("activity-line-stopped", &args)
                    }
                    None => cx.t_args("activity-line-waiting", &count(pending)),
                }),
                action: Some(Action::SyncNow),
                see_changes: pending > 0,
            },
            Activity::Downloading { .. } | Activity::Idle { .. } => {
                if !signed_in(&status.session) {
                    return Self::signed_out_card(services.tracker().is_some(), cx);
                }
                let line = sync.last_ok.map_or_else(
                    || cx.t("activity-line-not-yet"),
                    |at| {
                        let mut args = FluentArgs::new();
                        args.set("when", ago(at, now, cx).to_string());
                        cx.t_args("activity-line-idle", &args)
                    },
                );
                Card {
                    tag: cx.t("activity-tag-up-to-date"),
                    tag_color: c.success,
                    line,
                    action: Some(Action::SyncNow),
                    see_changes: false,
                }
            }
        }
    }

    /// The card while nobody is signed in.
    fn signed_out_card(has_tracker: bool, cx: &App) -> Card {
        Card {
            tag: cx.t("activity-tag-signed-out"),
            tag_color: Theme::get(cx).colors.text_muted,
            line: cx.t(if has_tracker {
                "activity-line-signed-out"
            } else {
                "activity-line-no-tracker"
            }),
            action: has_tracker.then_some(Action::SignIn),
            see_changes: false,
        }
    }

    /// A download row's cover: the one of the work it was picked for, by
    /// the rule every cover follows; the plain tile without one.
    fn download_cover(
        d: &Download,
        (file, url): &DownloadArt,
        images: &Entity<ImageCache>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = d.id;
        let sources = super::cover::sources(file.as_deref(), url.as_ref());
        let art = (!sources.is_empty())
            .then(|| super::cover::first_of(&d.name, &sources, images, false, theme.radii.sm, cx));
        div()
            .debug_selector(move || format!("activity-download-cover-{id}"))
            .w(px(34.0))
            .h(px(48.0))
            .flex_none()
            .rounded(theme.radii.sm)
            .overflow_hidden()
            .bg(theme.colors.anime.1)
            .children(art)
    }

    fn download_row(
        d: &Download,
        art: &DownloadArt,
        images: &Entity<ImageCache>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = theme.colors;
        let id = d.id;
        let mut meta = FluentArgs::new();
        meta.set("rate", rate(d.rate));
        meta.set("peers", d.peers);
        div()
            .flex()
            .gap(px(10.0))
            .items_center()
            .px(theme.spacing.md)
            .py(theme.spacing.sm)
            .rounded(theme.radii.lg)
            .child(Self::download_cover(d, art, images, theme, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .gap(theme.spacing.sm)
                            .text_size(px(12.5))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(d.name.clone()),
                            )
                            .child(
                                div()
                                    .text_color(c.text_muted)
                                    .child(format!("{:.0}%", d.progress.clamp(0.0, 1.0) * 100.0)),
                            ),
                    )
                    .child(
                        div()
                            .h(px(4.0))
                            .rounded(px(2.0))
                            .bg(c.border_strong)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .rounded(px(2.0))
                                    .w(relative(d.progress.clamp(0.0, 1.0)))
                                    .bg(c.download),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(c.text_muted)
                            .child(cx.t_args("activity-download-meta", &meta)),
                    ),
            )
            .child(
                div()
                    .id(("activity-download-toggle", id))
                    .debug_selector(|| "activity-download-toggle".into())
                    .size(px(32.0))
                    .flex_none()
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(c.text_muted)
                    .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                    .cursor_pointer()
                    .tooltip(tooltip(cx.t(if d.paused {
                        "activity-resume"
                    } else {
                        "activity-pause"
                    })))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ActivityEvent::ToggleDownload(id));
                    }))
                    .child(icon(
                        if d.paused { Icon::Play } else { Icon::Pause },
                        14.0,
                        c.text_muted,
                    )),
            )
    }

    fn popover(
        &self,
        activity: &Activity,
        now: SystemTime,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let card = self.card(activity, now, cx);
        let services = self.services.read(cx);
        let network = services.network();
        let downloads = services.downloads().to_vec();
        let picks: Vec<DownloadPick> = downloads.iter().map(|d| (d.remote, d.work)).collect();
        let arts = {
            let mut held = self.arts.borrow_mut();
            match held.as_ref() {
                Some((was, arts)) if *was == picks => Rc::clone(arts),
                _ => {
                    let arts = Rc::new(services.download_covers(&picks));
                    *held = Some((picks, Rc::clone(&arts)));
                    arts
                }
            }
        };
        let covers = self.covers_row(cx);
        let conflicts = self.conflicts(cx);
        let (net, net_color) = match network {
            Network::Online => (Some(cx.t("activity-online")), c.success),
            Network::Offline => (Some(cx.t("activity-no-connection")), c.warning),
            Network::Unknown => (None, c.text_muted),
        };
        let bottom = if self.narrow { 48.0 } else { 52.0 };
        // The chip sits 14 px above the window's bottom edge; keep 16 px
        // free above the popover.
        let max_h = (window.viewport_size().height - px(bottom + 14.0 + 16.0)).max(px(160.0));
        deferred(
            div()
                .id("activity-popover")
                .debug_selector(|| "activity-popover".into())
                .absolute()
                .left_0()
                .bottom(px(bottom))
                .w(px(POPOVER_WIDTH))
                .max_h(max_h)
                .overflow_hidden()
                .p(px(6.0))
                .flex()
                .flex_col()
                .bg(c.surface)
                .border_1()
                .border_color(c.border_strong)
                .rounded(theme.radii.xl)
                .shadow(vec![BoxShadow {
                    color: hsla(0.0, 0.0, 0.0, 0.55),
                    offset: point(px(0.0), px(18.0)),
                    blur_radius: px(48.0),
                    spread_radius: px(0.0),
                    inset: false,
                }])
                .occlude()
                .cursor_default()
                .line_height(relative(1.45))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if !this.chip_hovered {
                        this.close(cx);
                    }
                }))
                .child(Self::header(net, net_color, &theme, cx))
                .child(super::scrollbar::scrollbar(
                    "activity-body",
                    self.scroll.handle(),
                    smooth_scroll(
                        &self.scroll,
                        div()
                            .id("activity-body")
                            .debug_selector(|| "activity-body".into())
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(self.scroll.handle())
                            .pr(super::scrollbar::LANE)
                            .flex()
                            .flex_col()
                            .child(Self::card_element(card, &theme, cx))
                            .when(conflicts > 0, |d| {
                                d.child(Self::needs_you(conflicts, &theme, cx))
                            })
                            .child(Self::downloads(&downloads, &arts, &self.images, &theme, cx)),
                    ),
                ))
                .when_some(covers, |d, row| d.child(Self::covers(row, &theme, cx))),
        )
        .with_priority(1)
    }

    /// The downloads section: its heading and a row each, with the
    /// cover sources of each one's work in `arts`.
    fn downloads(
        downloads: &[Download],
        arts: &[DownloadArt],
        images: &Entity<ImageCache>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = theme.colors;
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(theme.spacing.md)
                    .pt(theme.spacing.md)
                    .pb(theme.spacing.xs)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text_muted)
                    .child(cx.t("activity-downloads")),
            )
            .when(downloads.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(|| "activity-no-downloads".into())
                        .px(theme.spacing.md)
                        .pt(theme.spacing.xs)
                        .pb(px(10.0))
                        .text_size(px(12.5))
                        .text_color(c.text_muted)
                        .child(cx.t("activity-nothing-downloading")),
                )
            })
            .children(
                downloads
                    .iter()
                    .zip(arts)
                    .map(|(d, art)| {
                        Self::download_row(d, art, images, theme, cx).into_any_element()
                    })
                    .collect::<Vec<_>>(),
            )
    }

    /// The popover's title and the connection.
    fn header(
        net: Option<SharedString>,
        net_color: Rgba,
        theme: &Theme,
        cx: &App,
    ) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .px(theme.spacing.md)
            .pt(px(10.0))
            .pb(theme.spacing.sm)
            .child(
                div()
                    .text_size(theme.text.body)
                    .font_weight(FontWeight::BOLD)
                    .child(cx.t("activity-title")),
            )
            .when_some(net, |d, net| {
                d.child(
                    div()
                        .debug_selector(|| "activity-network".into())
                        .text_size(px(11.5))
                        .text_color(net_color)
                        .child(net),
                )
            })
    }

    /// The popover's last row while covers load, like a download: how
    /// many are left, and a bar of how far the batch has come. It goes
    /// away a moment after nothing is loading.
    fn covers(row: CoversRow, theme: &Theme, cx: &App) -> impl IntoElement {
        let c = theme.colors;
        let CoversRow { left, done } = row;
        div()
            .debug_selector(|| "activity-covers".into())
            .mx(px(6.0))
            .mt(px(2.0))
            .mb(px(6.0))
            .px(px(6.0))
            .pt(px(10.0))
            .pb(theme.spacing.xs)
            .border_t_1()
            .border_color(c.border)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(theme.spacing.sm)
                    .text_size(px(12.0))
                    .child(
                        div()
                            .text_color(c.text_sub)
                            .child(cx.t("activity-loading-covers")),
                    )
                    .child(
                        div()
                            .debug_selector(|| "activity-covers-left".into())
                            .text_color(c.text_muted)
                            .child(cx.t_args("activity-covers-left", &count(left))),
                    ),
            )
            .child(
                div()
                    .h(px(4.0))
                    .rounded(px(2.0))
                    .bg(c.border_strong)
                    .overflow_hidden()
                    .child(
                        div()
                            .debug_selector(|| "activity-covers-bar".into())
                            .h_full()
                            .rounded(px(2.0))
                            .w(relative(done.clamp(0.0, 1.0)))
                            .bg(c.download),
                    ),
            )
    }

    fn card_element(card: Card, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme.colors;
        div()
            .px(theme.spacing.md)
            .py(px(10.0))
            .rounded(theme.radii.lg)
            .bg(c.surface_low)
            .flex()
            .flex_col()
            .gap(theme.spacing.sm)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(icon(Icon::Refresh, 16.0, c.text_sub))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(cx.t("activity-tracker")),
                    )
                    .child(
                        div()
                            .debug_selector(|| "activity-tag".into())
                            .ml_auto()
                            .text_size(px(11.5))
                            .text_color(card.tag_color)
                            .child(card.tag),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "activity-line".into())
                    .text_size(px(12.5))
                    .text_color(c.text_muted)
                    .child(card.line),
            )
            .when_some(card.action, |d, action| {
                d.child(
                    div()
                        .flex()
                        .gap(theme.spacing.sm)
                        .child(
                            div()
                                .id("activity-action")
                                .debug_selector(|| "activity-action".into())
                                .h(px(32.0))
                                .px(theme.spacing.md)
                                .flex()
                                .items_center()
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(c.border_strong)
                                .bg(c.surface_raised)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.text)
                                .hover(move |s| s.bg(c.border_strong))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| this.act(action, cx)))
                                .child(cx.t(action.label())),
                        )
                        .when(card.see_changes, |d| {
                            d.child(
                                div()
                                    .id("activity-see-changes")
                                    .debug_selector(|| "activity-see-changes".into())
                                    .h(px(32.0))
                                    .px(theme.spacing.md)
                                    .flex()
                                    .items_center()
                                    .rounded(px(8.0))
                                    .text_size(px(12.5))
                                    .text_color(c.text_sub)
                                    .hover(move |s| s.bg(c.surface_raised).text_color(c.text))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.act(Action::SeeChanges, cx);
                                    }))
                                    .child(cx.t(Action::SeeChanges.label())),
                            )
                        }),
                )
            })
    }
}

impl Render for ActivityIndicator {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let activity = self.activity(cx);
        let now = SystemTime::now();
        let has_tracker = self.services.read(cx).tracker().is_some();
        let words = words(&activity, has_tracker, now, cx);
        let open = self.open;
        div()
            .id("activity")
            .relative()
            .flex()
            .when(self.narrow, Styled::justify_center)
            .child(self.chip(&activity, &words, cx))
            .when(open, |d| d.child(self.popover(&activity, now, window, cx)))
    }
}

#[cfg(test)]
mod tests;
