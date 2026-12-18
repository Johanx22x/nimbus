// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's root view: the navigation bar, the current screen and
//! notices. It owns the [`History`] and handles the navigation actions.

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    MouseButton, NavigationDirection, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px,
};

use super::{
    Back, Navigate, button,
    first_run::{Finished, FirstRunView},
    folders::FoldersView,
    library::LibraryView,
    lists::{DialogEvent, ListDialog, OpenListDialog},
    login::LoginView,
    reader::ReaderView,
    settings::SettingsView,
    work::WorkView,
};
use crate::{
    account::Account,
    desktop::{
        instance::InstanceEvent,
        uri::{AppUri, UriError, UriTarget},
    },
    i18n::Translate,
    images::ImageCache,
    links::{LinkEvent, LinkInbox},
    nav::{History, Route},
    prefs::Prefs,
    services::{Services, convert, library::ListSel, sync::Notice},
    shell::{GoBack, GoForward, ShowAccount, ShowLibrary, ShowSettings},
    theme::Theme,
};

/// The root view.
pub struct AppRoot {
    history: History,
    focus: FocusHandle,
    services: Entity<Services>,
    library: Entity<LibraryView>,
    work: Entity<WorkView>,
    reader: Entity<ReaderView>,
    login: Entity<LoginView>,
    account: Entity<Account>,
    settings: Entity<SettingsView>,
    first_run: Entity<FirstRunView>,
    inbox: Entity<LinkInbox>,
    dialog: Option<Entity<ListDialog>>,
    notice: Option<UriError>,
}

impl AppRoot {
    /// Builds the screens and focuses the root, so shortcuts work at once.
    pub fn new(
        images: Entity<ImageCache>,
        services: Entity<Services>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inbox = cx.new(|_| LinkInbox::default());
        let library = cx.new(|cx| LibraryView::new(services.clone(), images.clone(), cx));
        let work = cx.new(|cx| WorkView::new(services.clone(), images, cx));
        let reader = cx.new(|_| ReaderView::new());
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account.clone(), services.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let settings =
            cx.new(|cx| SettingsView::new(services.clone(), login.clone(), folders.clone(), cx));
        let first_run = cx.new(|cx| {
            FirstRunView::new(
                services.clone(),
                account.clone(),
                folders,
                login.clone(),
                cx,
            )
        });
        cx.subscribe_in(&first_run, window, |this, _, _: &Finished, window, cx| {
            this.history = History::default();
            window.focus(&this.focus, cx);
            cx.notify();
        })
        .detach();
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&library, |this, _, Navigate(route), cx| {
            this.navigate(*route, cx);
        })
        .detach();
        cx.subscribe_in(
            &library,
            window,
            |this, _, request: &OpenListDialog, window, cx| {
                this.open_dialog(request.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe(&work, |this, _, Navigate(route), cx| {
            this.navigate(*route, cx);
        })
        .detach();
        cx.subscribe(&work, |this, _, _: &Back, cx| this.back(cx))
            .detach();
        cx.subscribe_in(
            &work,
            window,
            |this, _, request: &OpenListDialog, window, cx| {
                this.open_dialog(request.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe(&inbox, |this, _, event: &LinkEvent, cx| match *event {
            // The first run shows the account panel itself.
            LinkEvent::Arrived(UriTarget::Auth) if Prefs::settings(cx).first_run.is_none() => {
                this.navigate(Route::Login, cx);
            }
            LinkEvent::Arrived(_) => {}
            LinkEvent::Rejected(err) => {
                this.notice = Some(err);
                cx.notify();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            history: History::default(),
            focus,
            services,
            library,
            work,
            reader,
            login,
            account,
            settings,
            first_run,
            inbox,
            dialog: None,
            notice: None,
        }
    }

    /// The history, for tests and the window title.
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The sign-in flow, for tests.
    #[must_use]
    pub fn account(&self) -> &Entity<Account> {
        &self.account
    }

    /// The open dialog, for tests.
    #[must_use]
    pub fn dialog(&self) -> Option<&Entity<ListDialog>> {
        self.dialog.as_ref()
    }

    /// The work page, for tests.
    #[must_use]
    pub fn work_view(&self) -> &Entity<WorkView> {
        &self.work
    }

    fn open_dialog(
        &mut self,
        request: OpenListDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = self.services.clone();
        let dialog = cx.new(|cx| ListDialog::new(services, request, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &DialogEvent, window, cx| {
                if let DialogEvent::Created { kind, name } = event {
                    let tab = convert::remote_tab(*kind);
                    let list = ListSel::Custom(name.clone());
                    this.library
                        .update(cx, |l, cx| l.select_list(tab, list, cx));
                }
                this.dialog = None;
                window.focus(&this.focus, cx);
                cx.notify();
            },
        )
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }

    /// What the work page's back button says: the screen behind it.
    fn back_label(&self, cx: &mut Context<Self>) -> SharedString {
        match self.history.previous() {
            Some(Route::Library) | None => self.library.read(cx).back_label(cx),
            Some(Route::Settings) => cx.t("nav-settings"),
            Some(Route::Login) => cx.t("nav-account"),
            Some(Route::Work(_) | Route::Reader(_)) => cx.t("nav-back"),
        }
    }

    /// Tells the screen now on top what it shows.
    fn sync_screen(&mut self, cx: &mut Context<Self>) {
        match self.history.current() {
            Route::Reader(work) => self.reader.update(cx, |reader, cx| reader.open(work, cx)),
            Route::Work(work) => {
                let label = self.back_label(cx);
                self.work.update(cx, |w, cx| w.open(work, label, cx));
            }
            _ => {}
        }
    }

    /// Shows `route`.
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.history.navigate(route) {
            self.sync_screen(cx);
            cx.notify();
        } else if let Route::Reader(_) = route {
            self.sync_screen(cx);
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.history.back() {
            self.sync_screen(cx);
            cx.notify();
        }
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        if self.history.forward() {
            self.sync_screen(cx);
            cx.notify();
        }
    }

    /// Handles what the instance handoff delivers.
    pub fn handle_instance_event(
        &mut self,
        event: InstanceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InstanceEvent::Activate { activation_token } => {
                raise(window, activation_token.as_deref());
            }
            InstanceEvent::Open {
                uris,
                rejected,
                activation_token,
            } => {
                // Targets only: the links themselves may carry a token.
                let targets: Vec<_> = uris.iter().map(AppUri::target).collect();
                tracing::info!(?targets, refused = rejected.len(), "links received");
                raise(window, activation_token.as_deref());
                self.inbox
                    .update(cx, |inbox, cx| inbox.receive(uris, &rejected, cx));
            }
            InstanceEvent::Action { name } => {
                tracing::info!("ignored desktop action {name:?}: none are exported");
            }
        }
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let notice = self.services.read(cx).status().notice();
        div()
            .w(theme.layout.sidebar)
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px(px(14.0))
            .py(px(22.0))
            .border_r_1()
            .border_color(c.border)
            .bg(c.sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(theme.spacing.md)
                    .pt(theme.spacing.xs)
                    .pb(px(22.0))
                    .text_size(px(20.0))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .child(div().size(px(26.0)).rounded(px(8.0)).bg(linear_gradient(
                        135.0,
                        linear_color_stop(c.accent_hover, 0.0),
                        linear_color_stop(gpui::rgb(0x00e0_862b), 1.0),
                    )))
                    .child(domain::product::NAME),
            )
            .child(self.nav_entry("nav-library", cx.t("nav-library"), Route::Library, cx))
            .child(self.nav_entry("nav-settings", cx.t("nav-settings"), Route::Settings, cx))
            .child(self.nav_entry("nav-account", cx.t("nav-account"), Route::Login, cx))
            .child(div().flex_1())
            .when_some(notice, |d, notice| d.child(Self::sync_line(notice, cx)))
    }

    /// The one quiet line the sidebar shows when sync needs attention.
    fn sync_line(notice: Notice, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let (text, route) = match notice {
            Notice::Waiting(n) => {
                let mut args = FluentArgs::new();
                args.set("count", n);
                (cx.t_args("sync-waiting", &args), Route::Settings)
            }
            Notice::Refused(n) => {
                let mut args = FluentArgs::new();
                args.set("count", n);
                (cx.t_args("sync-refused", &args), Route::Settings)
            }
            Notice::SignInExpired => (cx.t("sync-expired"), Route::Login),
        };
        div()
            .id("sync-notice")
            .debug_selector(|| "sync-notice".into())
            .min_h(px(40.0))
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .rounded(px(8.0))
            .text_size(theme.text.small)
            .text_color(c.text_muted)
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface))
            .on_click(cx.listener(move |this, _, _, cx| this.navigate(route, cx)))
            .child(
                div()
                    .size(px(6.0))
                    .flex_none()
                    .rounded_full()
                    .bg(c.text_muted),
            )
            .child(text)
    }

    fn nav_entry(
        &self,
        id: &'static str,
        label: SharedString,
        route: Route,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let current = match self.history.current() {
            Route::Work(_) | Route::Reader(_) => Route::Library,
            r => r,
        };
        let on = current == route;
        div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .h(theme.layout.control)
            .px(theme.spacing.md)
            .flex()
            .items_center()
            .gap(theme.spacing.md)
            .rounded(px(9.0))
            .text_size(theme.text.body)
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
            .on_click(cx.listener(move |this, _, _, cx| this.navigate(route, cx)))
            .child(
                div()
                    .size(px(8.0))
                    .rounded_full()
                    .when(on, |d| d.bg(c.accent)),
            )
            .child(label)
    }

    fn notice_bar(err: UriError, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let reason = cx.t(match err {
            UriError::TooLong => "link-error-too-long",
            UriError::BadCharacter => "link-error-bad-character",
            UriError::WrongScheme => "link-error-wrong-scheme",
            UriError::UnknownHost => "link-error-unknown-host",
            UriError::UnexpectedPath => "link-error-unexpected-path",
        });
        let mut args = FluentArgs::new();
        args.set("reason", reason.to_string());
        div()
            .flex()
            .items_center()
            .justify_between()
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .bg(theme.colors.surface_hover)
            .text_color(theme.colors.text)
            .child(cx.t_args("notice-link-rejected", &args))
            .child(button(
                "notice-dismiss",
                cx.t("notice-dismiss"),
                false,
                cx,
                cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                }),
            ))
    }
}

impl Render for AppRoot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        if Prefs::settings(cx).first_run.is_some() {
            return div()
                .id("root")
                .track_focus(&self.focus)
                .size_full()
                .child(self.first_run.clone())
                .into_any_element();
        }
        let screen = match self.history.current() {
            Route::Library => self.library.clone().into_any_element(),
            Route::Work(_) => self.work.clone().into_any_element(),
            Route::Reader(_) => self.reader.clone().into_any_element(),
            Route::Settings => self.settings.clone().into_any_element(),
            Route::Login => div()
                .p(theme.spacing.xl)
                .flex()
                .flex_col()
                .gap(theme.spacing.lg)
                .max_w(px(760.0))
                .child(super::headline(cx.t("login-title"), cx))
                .child(self.login.clone())
                .into_any_element(),
        };
        div()
            .id("root")
            .track_focus(&self.focus)
            .key_context("shell")
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.back(cx)))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| this.forward(cx)))
            .on_action(
                cx.listener(|this, _: &ShowLibrary, _, cx| this.navigate(Route::Library, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowSettings, _, cx| this.navigate(Route::Settings, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowAccount, _, cx| this.navigate(Route::Login, cx)))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| this.back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| this.forward(cx)),
            )
            .relative()
            .size_full()
            .flex()
            .bg(theme.colors.background)
            .text_color(theme.colors.text)
            .font_family(theme.font_family.clone())
            .text_size(theme.text.body)
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when_some(self.notice, |this, err| {
                        this.child(Self::notice_bar(err, cx))
                    })
                    .child(div().flex_1().min_h_0().child(screen)),
            )
            .when_some(self.dialog.clone(), |d, dialog| {
                d.child(
                    div()
                        .id("dialog-backdrop")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.colors.backdrop)
                        .occlude()
                        .child(dialog),
                )
            })
            .into_any_element()
    }
}

/// Brings the window forward for another launch.
///
/// The launcher's activation token would let the compositor focus the
/// window, but GPUI 0.3.0 has no way to hand one over: `activate_window`
/// asks the compositor for a fresh token without a recent input event,
/// which focus-stealing prevention may refuse. The window then at least
/// asks for attention: urgency on X11. On Wayland `request_attention` does
/// nothing, but some compositors mark the window from the activation
/// request alone.
fn raise(window: &Window, activation_token: Option<&str>) {
    if activation_token.is_some() {
        tracing::debug!("the launcher's activation token is unused: GPUI cannot pass it on");
    }
    window.activate_window();
    window.request_attention();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use domain::product;
    use gpui::TestAppContext;
    use tracker::{
        ListStatus, MediaKind as RKind,
        fake::{self, FakeWrite},
    };

    use super::*;
    use crate::{
        i18n::I18n,
        prefs::Prefs,
        services::{
            model::RemoteSnapshot,
            session::{Fixed, SessionState},
            sync::SyncStatus,
            worker::Event,
        },
        settings::SettingsStore,
        theme::Theme,
    };

    fn services(cx: &mut gpui::App) -> Entity<Services> {
        cx.new(|_| Services::detached())
    }

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
            cx.bind_keys(crate::shell::key_bindings());
        });
    }

    #[gpui::test]
    fn a_login_link_opens_the_login_screen(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        let uri = AppUri::parse(&format!("{}://auth#x", product::URI_SCHEME)).unwrap();
        cx.update(|window, cx| {
            root.update(cx, |root, cx| {
                root.handle_instance_event(
                    InstanceEvent::Open {
                        uris: vec![uri],
                        rejected: vec![UriError::UnknownHost],
                        activation_token: None,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        root.read_with(cx, |root, cx| {
            assert_eq!(root.history().current(), Route::Login);
            assert!(
                !root.inbox.read(cx).has(UriTarget::Auth),
                "the account flow took the link"
            );
            assert_eq!(root.notice, Some(UriError::UnknownHost));
        });
        assert!(
            cx.debug_bounds("login-problem").is_some(),
            "no sign-in was started, so the link is refused on screen"
        );
    }

    #[gpui::test]
    fn keyboard_shortcuts_navigate(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-,");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Settings);
        });
        cx.simulate_keystrokes("alt-left");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });
        cx.simulate_keystrokes("alt-right");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Settings);
        });
    }

    fn status(session: SessionState, pending: usize) -> Event {
        Event::Status(SyncStatus {
            session,
            pending,
            refused: 0,
            last_error: None,
            sign_out_pending: false,
        })
    }

    fn signed_in() -> SessionState {
        SessionState::SignedIn {
            name: "example-reader".into(),
        }
    }

    #[gpui::test]
    fn the_sync_line_is_silent_while_healthy(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        services.update(cx, |s, cx| s.apply(status(signed_in(), 0), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("sync-notice").is_none());

        services.update(cx, |s, cx| s.apply(status(signed_in(), 3), cx));
        cx.run_until_parked();
        let line = cx
            .debug_bounds("sync-notice")
            .expect("waiting changes show");
        cx.simulate_click(line.center(), gpui::Modifiers::none());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Settings);
        });

        services.update(cx, |s, cx| {
            let refused = SyncStatus {
                session: signed_in(),
                pending: 0,
                refused: 2,
                last_error: None,
                sign_out_pending: false,
            };
            s.apply(Event::Status(refused), cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("sync-notice").is_some(),
            "refused changes show"
        );

        services.update(cx, |s, cx| s.apply(status(SessionState::Expired, 3), cx));
        cx.run_until_parked();
        let line = cx
            .debug_bounds("sync-notice")
            .expect("an expired sign-in shows");
        cx.simulate_click(line.center(), gpui::Modifiers::none());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Login);
        });
        assert!(
            cx.debug_bounds("login-connect").is_some(),
            "\"Sign in again\" lands on the connect button"
        );
    }

    #[gpui::test]
    fn the_first_run_walks_its_steps_saves_each_and_ends_in_the_library(cx: &mut TestAppContext) {
        use crate::settings::FirstRunStep;
        init(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        cx.update(|cx| cx.set_global(Prefs::new(SettingsStore::load(path.clone()))));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services(cx), window, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("nav-library").is_none(), "no shell yet");
        let next = |cx: &mut gpui::VisualTestContext| {
            let at = cx.debug_bounds("first-run-next").expect("next is drawn");
            cx.simulate_click(at.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let saved = || SettingsStore::load(path.clone()).get().first_run;

        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Folders));
        assert!(cx.debug_bounds("folders-pick").is_some());
        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Tracker));
        assert!(
            cx.debug_bounds("login-connect").is_some(),
            "the tracker step offers to connect"
        );
        let back = cx.debug_bounds("first-run-back").unwrap();
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        assert_eq!(saved(), Some(FirstRunStep::Folders));
        next(cx);
        // Skip the tracker.
        next(cx);
        assert_eq!(saved(), Some(FirstRunStep::Done));
        next(cx);
        assert_eq!(saved(), None, "finished for good");
        assert!(cx.debug_bounds("nav-library").is_some());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });
    }

    fn remote() -> RemoteSnapshot {
        RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                1,
                "Kite Season",
                ListStatus::Current,
                3,
            )],
            custom_lists: std::collections::BTreeMap::default(),
            owner: None,
        }
    }

    #[gpui::test]
    fn the_work_page_says_where_back_goes_and_every_back_returns(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let services = cx.new(|_| Services::detached());
        services.update(cx, |s, cx| s.apply(Event::Remote(Arc::new(remote())), cx));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        let open = |cx: &mut gpui::VisualTestContext| {
            let card = cx.debug_bounds("card-0").expect("the card is drawn");
            cx.simulate_click(card.center(), gpui::Modifiers::none());
            root.read_with(cx, |root, _| {
                assert!(matches!(root.history().current(), Route::Work(_)));
            });
        };

        open(cx);
        root.read_with(cx, |root, cx| {
            assert_eq!(root.work_view().read(cx).back_label(), "Library · Watching");
        });
        let back = cx
            .debug_bounds("work-back")
            .expect("the back button is drawn");
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });

        open(cx);
        cx.simulate_keystrokes("alt-left");
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });

        open(cx);
        let at = cx.debug_bounds("work-back").unwrap().center();
        cx.simulate_event(gpui::MouseDownEvent {
            button: MouseButton::Navigate(NavigationDirection::Back),
            position: at,
            modifiers: gpui::Modifiers::none(),
            click_count: 1,
            first_mouse: false,
        });
        root.read_with(cx, |root, _| {
            assert_eq!(root.history().current(), Route::Library);
        });
    }

    #[gpui::test]
    fn a_new_list_is_created_only_after_its_dry_run_is_confirmed(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let fake = f.fake.clone();
        let tracker: Arc<dyn tracker::Tracker> = fake.clone();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(tracker),
            tokens: Box::new(Fixed(Some(crate::services::sync::tests::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::from_millis(50),
            signed_out: false,
        };
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.expect("a tracker is configured");
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        // The startup scan asks for a pass; run it.
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert!(services.read_with(cx, |s, _| matches!(
            s.status().session,
            SessionState::SignedIn { .. }
        )));

        let new = cx
            .debug_bounds("list-new")
            .expect("signed in, so lists can be made");
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        assert!(root.read_with(cx, |root, _| root.dialog().is_some()));
        cx.simulate_input("Rainy days");
        cx.simulate_keystrokes("enter");
        assert_eq!(worker.pump(), 1, "the dry run is asked for");
        cx.run_until_parked();
        assert!(root.read_with(cx, |root, cx| {
            root.dialog()
                .is_some_and(|d| d.read(cx).reviewing().is_some())
        }));
        assert!(fake.writes().is_empty(), "the dry run sends nothing");
        assert!(!f.backups.exists(), "and backs nothing up");

        let confirm = cx.debug_bounds("dialog-confirm").expect("confirm is drawn");
        cx.simulate_click(confirm.center(), gpui::Modifiers::none());
        assert!(
            fake.writes().is_empty(),
            "nothing is sent before the worker runs it"
        );
        assert_eq!(worker.pump(), 1);
        cx.run_until_parked();
        assert!(root.read_with(cx, |root, _| root.dialog().is_none()));
        assert_eq!(
            fake.writes(),
            [FakeWrite::CreateList {
                kind: RKind::Anime,
                name: "Rainy days".into()
            }]
        );
        assert!(f.backups.exists(), "the lists were backed up first");
        root.read_with(cx, |root, cx| {
            assert_eq!(
                root.library.read(cx).list(),
                ListSel::Custom("Rainy days".into())
            );
        });
    }

    #[gpui::test]
    fn cancel_closes_the_dialog_without_sending(cx: &mut TestAppContext) {
        init(cx);
        let f = crate::services::sync::tests::fixture();
        let fake = f.fake.clone();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(fake.clone()),
            tokens: Box::new(Fixed(Some(crate::services::sync::tests::token()))),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
            signed_out: false,
        };
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        let new = cx.debug_bounds("list-new").unwrap();
        cx.simulate_click(new.center(), gpui::Modifiers::none());
        cx.simulate_input("Rainy days");
        cx.simulate_keystrokes("escape");
        assert!(root.read_with(cx, |root, _| root.dialog().is_none()));
        assert_eq!(worker.pump(), 0, "nothing was asked of the tracker");
        cx.run_until_parked();
        assert_eq!(fake.writes(), Vec::<FakeWrite>::new());
        assert!(!f.backups.exists());
    }

    /// Services over the fixture, with a fake secret store, run inline.
    fn signed_out_services(
        cx: &mut TestAppContext,
    ) -> (
        crate::services::sync::tests::Fixture,
        crate::services::session::FakeSecrets,
        Entity<Services>,
        crate::services::worker::Inline,
    ) {
        let f = crate::services::sync::tests::fixture();
        let secrets = crate::services::session::FakeSecrets::default();
        let config = crate::services::Config {
            store: Some(f.store.clone()),
            tracker: Some(f.fake.clone()),
            tokens: Box::new(secrets.clone()),
            folders: Vec::new(),
            backup_dir: f.backups.clone(),
            debounce: std::time::Duration::ZERO,
            signed_out: false,
        };
        let mut worker = None;
        let services = cx.new(|cx| {
            let (s, w) = Services::start_inline(config, cx);
            worker = w;
            s
        });
        let mut worker = worker.unwrap();
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        (f, secrets, services, worker)
    }

    fn open_link(root: &Entity<AppRoot>, uri: &str, cx: &mut gpui::VisualTestContext) {
        let uri = AppUri::parse(uri).unwrap();
        cx.update(|window, cx| {
            root.update(cx, |root, cx| {
                root.handle_instance_event(
                    InstanceEvent::Open {
                        uris: vec![uri],
                        rejected: Vec::new(),
                        activation_token: None,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    fn redirect(state: &str) -> String {
        format!(
            "{}://auth#access_token=fictional-session-token-0042&state={state}",
            product::URI_SCHEME
        )
    }

    #[gpui::test]
    fn a_replayed_link_signs_nothing_in_and_an_expired_session_offers_connect(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let (f, secrets, services, mut worker) = signed_out_services(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        root.update(cx, |root, cx| root.navigate(Route::Login, cx));
        cx.run_until_parked();
        let connect = cx.debug_bounds("login-connect").expect("connect is drawn");
        cx.simulate_click(connect.center(), gpui::Modifiers::none());
        let url = cx.opened_url().unwrap();
        let state = url.rsplit_once("state=").unwrap().1.to_owned();

        open_link(&root, &redirect(&state), cx);
        worker.pump();
        cx.run_until_parked();
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert!(cx.debug_bounds("login-sign-out").is_some(), "signed in");
        assert_eq!(secrets.state().saves, 1);

        // The same link again, as a browser might replay it.
        open_link(&root, &redirect(&state), cx);
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(secrets.state().saves, 1, "nothing was kept again");
        assert_eq!(
            root.read_with(cx, |r, cx| r.account().read(cx).problem().cloned()),
            Some(crate::account::Problem::NotPending)
        );
        assert!(
            cx.debug_bounds("login-sign-out").is_some(),
            "still signed in"
        );

        // The tracker stops taking the token: the panel follows.
        f.fake.fail_next(tracker::Error::Unauthorized);
        services.read_with(cx, |s, _| s.sync_now());
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert!(cx.debug_bounds("login-sign-out").is_none());
        assert!(cx.debug_bounds("login-connect").is_some());
    }

    #[gpui::test]
    fn the_first_runs_tracker_step_starts_clean_and_back_cancels_the_sign_in(
        cx: &mut TestAppContext,
    ) {
        use crate::{account::Phase, settings::FirstRunStep};
        init(cx);
        cx.update(|cx| Prefs::update(cx, |s| s.first_run = Some(FirstRunStep::Folders)));
        let (_f, secrets, services, mut worker) = signed_out_services(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) =
            cx.add_window_view(|window, cx| AppRoot::new(images, services.clone(), window, cx));
        cx.run_until_parked();
        let account = root.read_with(cx, |r, _| r.account().clone());
        // A stray link on the folders step leaves a problem behind.
        open_link(&root, &redirect("stray"), cx);
        assert!(account.read_with(cx, |a, _| a.problem().is_some()));

        let next = cx.debug_bounds("first-run-next").unwrap();
        cx.simulate_click(next.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(account.read_with(cx, |a, _| a.problem().cloned()), None);

        let connect = cx.debug_bounds("login-connect").unwrap();
        cx.simulate_click(connect.center(), gpui::Modifiers::none());
        let url = cx.opened_url().unwrap();
        let state = url.rsplit_once("state=").unwrap().1.to_owned();
        let back = cx.debug_bounds("first-run-back").unwrap();
        cx.simulate_click(back.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(account.read_with(cx, |a, _| a.phase().clone()), Phase::Idle);
        open_link(&root, &redirect(&state), cx);
        worker.pump();
        worker.pass();
        cx.run_until_parked();
        assert_eq!(
            secrets.state().saves,
            0,
            "the abandoned sign-in cannot finish"
        );
    }
}
