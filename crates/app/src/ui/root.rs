// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's root view: the navigation bar, the current screen and
//! notices. It owns the [`History`] and handles the navigation actions.

use fluent_bundle::FluentArgs;
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, MouseButton,
    NavigationDirection, ParentElement, Render, SharedString, Styled, Window, div,
    prelude::FluentBuilder as _,
};

use super::{Navigate, button, library::LibraryView, login::LoginView, reader::ReaderView};
use crate::{
    desktop::{
        instance::InstanceEvent,
        uri::{AppUri, UriError, UriTarget},
    },
    i18n::Translate,
    images::ImageCache,
    links::{LinkEvent, LinkInbox},
    nav::{History, Route},
    shell::{GoBack, GoForward, ShowAccount, ShowLibrary, ShowSettings},
    theme::Theme,
};

/// The root view.
pub struct AppRoot {
    history: History,
    focus: FocusHandle,
    library: Entity<LibraryView>,
    reader: Entity<ReaderView>,
    login: Entity<LoginView>,
    inbox: Entity<LinkInbox>,
    notice: Option<UriError>,
}

impl AppRoot {
    /// Builds the screens and focuses the root, so shortcuts work at once.
    pub fn new(images: Entity<ImageCache>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inbox = cx.new(|_| LinkInbox::default());
        let library = cx.new(|cx| LibraryView::new(images, cx));
        let reader = cx.new(|_| ReaderView::new());
        let login = cx.new(|cx| LoginView::new(inbox.clone(), cx));
        cx.subscribe(&library, |this, _, Navigate(route), cx| {
            this.navigate(*route, cx);
        })
        .detach();
        cx.subscribe(&inbox, |this, _, event: &LinkEvent, cx| match *event {
            LinkEvent::Arrived(UriTarget::Auth) => this.navigate(Route::Login, cx),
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
            library,
            reader,
            login,
            inbox,
            notice: None,
        }
    }

    /// The history, for tests and the window title.
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Shows `route`.
    pub fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        if let Route::Reader(work) = route {
            self.reader.update(cx, |reader, cx| reader.open(work, cx));
        }
        if self.history.navigate(route) {
            cx.notify();
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if self.history.back() {
            self.sync_reader(cx);
            cx.notify();
        }
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        if self.history.forward() {
            self.sync_reader(cx);
            cx.notify();
        }
    }

    fn sync_reader(&self, cx: &mut Context<Self>) {
        if let Route::Reader(work) = self.history.current() {
            self.reader.update(cx, |reader, cx| reader.open(work, cx));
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

    fn nav_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let back_label = cx.t("nav-back");
        let forward_label = cx.t("nav-forward");
        let library = cx.t("nav-library");
        let settings = cx.t("nav-settings");
        let account = cx.t("nav-account");
        div()
            .flex()
            .items_center()
            .gap(theme.spacing.sm)
            .px(theme.spacing.lg)
            .py(theme.spacing.sm)
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(button(
                "nav-back",
                back_label,
                false,
                cx,
                cx.listener(|this, _, _, cx| this.back(cx)),
            ))
            .child(button(
                "nav-forward",
                forward_label,
                false,
                cx,
                cx.listener(|this, _, _, cx| this.forward(cx)),
            ))
            .child(div().w(theme.spacing.lg))
            .child(self.nav_entry("nav-library", library, Route::Library, cx))
            .child(self.nav_entry("nav-settings", settings, Route::Settings, cx))
            .child(self.nav_entry("nav-account", account, Route::Login, cx))
    }

    fn nav_entry(
        &self,
        id: &'static str,
        label: SharedString,
        route: Route,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        button(
            id,
            label,
            self.history.current() == route,
            cx,
            cx.listener(move |this, _, _, cx| this.navigate(route, cx)),
        )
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
        let screen = match self.history.current() {
            Route::Library => self.library.clone().into_any_element(),
            Route::Work(work) => {
                let this = cx.entity().downgrade();
                super::work::render(work, cx, move |route, cx| {
                    let _ = this.update(cx, |this, cx| this.navigate(route, cx));
                })
                .into_any_element()
            }
            Route::Reader(_) => self.reader.clone().into_any_element(),
            Route::Settings => super::settings::render(cx).into_any_element(),
            Route::Login => self.login.clone().into_any_element(),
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
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.background)
            .text_color(theme.colors.text)
            .font_family(theme.font_family.clone())
            .text_size(theme.text.body)
            .child(self.nav_bar(cx))
            .when_some(self.notice, |this, err| {
                this.child(Self::notice_bar(err, cx))
            })
            .child(div().flex_1().min_h_0().child(screen))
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
    use domain::product;
    use gpui::TestAppContext;

    use super::*;
    use crate::{i18n::I18n, prefs::Prefs, settings::SettingsStore, theme::Theme};

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.set_global(I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
            cx.bind_keys(crate::shell::key_bindings());
        });
    }

    #[gpui::test]
    fn a_login_link_opens_the_login_screen_and_waits_there(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, window, cx));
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
            assert!(root.inbox.read(cx).has(UriTarget::Auth));
            assert_eq!(root.notice, Some(UriError::UnknownHost));
        });
    }

    #[gpui::test]
    fn keyboard_shortcuts_navigate(cx: &mut TestAppContext) {
        init(cx);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let (root, cx) = cx.add_window_view(|window, cx| AppRoot::new(images, window, cx));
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
}
