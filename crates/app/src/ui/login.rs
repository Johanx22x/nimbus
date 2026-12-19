// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker account panel: connect, the paste fallback, the account
//! check, sign out. The login screen shows it, and so do the settings
//! screen's Tracker section and the first run. The flow itself is
//! [`Account`].

use fluent_bundle::FluentArgs;
use gpui::{
    AnimationExt as _, AppContext as _, Context, Entity, ImageSource, IntoElement, ObjectFit,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, StyledImage as _,
    Window, div, img, prelude::FluentBuilder as _, px, relative,
};
use tracker::{
    ImageUrl, LoginFlow, TitleLanguage,
    login::MAX_URI_LEN,
    secret::{StoreStatus, Unavailable},
};

use super::{
    cover, ghost_button, hint,
    icons::{Icon, icon},
    input::{FieldEvent, TextField},
    primary_button,
};
use crate::{
    account::{Account, Phase, problem_text},
    i18n::Translate,
    images::{ImageCache, ImageState},
    prefs::Prefs,
    services::{Services, session::SessionState},
    theme::Theme,
};

/// The account panel.
pub struct LoginView {
    account: Entity<Account>,
    services: Entity<Services>,
    field: Entity<TextField>,
    last_phase: Phase,
    /// Where the account's profile picture is loaded; without it the
    /// card shows the initial only.
    images: Option<Entity<ImageCache>>,
    /// The login screen's scroll, when the window is too short for it.
    scroll: gpui::ScrollHandle,
}

impl LoginView {
    /// A panel for `account`.
    pub fn new(
        account: Entity<Account>,
        services: Entity<Services>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&account, |this: &mut Self, account, cx| {
            // Whatever the sign-in did, a pasted code is not kept around.
            let phase = account.read(cx).phase().clone();
            if phase != this.last_phase {
                this.field.update(cx, TextField::clear);
                this.last_phase = phase;
            }
            cx.notify();
        })
        .detach();
        cx.observe(&services, |_, _, cx| cx.notify()).detach();
        // The first run ending changes what the panel shows.
        cx.observe_global::<Prefs>(|_, cx| cx.notify()).detach();
        let field =
            cx.new(|cx| TextField::new(cx.t("login-paste-placeholder"), MAX_URI_LEN, cx).masked());
        cx.subscribe(&field, |this, _, event, cx| match event {
            FieldEvent::Submit => this.submit(cx),
            FieldEvent::Cancel => {
                this.field.update(cx, TextField::clear);
                this.account.update(cx, Account::cancel);
            }
            FieldEvent::Changed => {}
        })
        .detach();
        Self {
            account,
            services,
            field,
            last_phase: Phase::Idle,
            images: None,
            scroll: gpui::ScrollHandle::new(),
        }
    }

    /// Loads the account's profile picture through `images`, the app's
    /// image cache, so it shows in place of the initial once loaded.
    #[must_use]
    pub fn with_images(mut self, images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        self.images = Some(images);
        self
    }

    /// The account's avatar: its profile picture once it has loaded, else
    /// its initial on a colour picked from the name (while it loads, when
    /// it fails and when there is none). Both are the same circle, so the
    /// card does not move when the picture arrives.
    fn avatar(
        &self,
        name: &str,
        picture: Option<&ImageUrl>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let loaded = picture.zip(self.images.as_ref()).and_then(|(url, images)| {
            match cover::remote_state(url, images, cx) {
                Some(ImageState::Ready(image)) => Some(image),
                Some(ImageState::Loading | ImageState::Failed(_)) | None => None,
            }
        });
        let Some(image) = loaded else {
            return initial(name, cx);
        };
        div()
            .debug_selector(|| "login-avatar-image".into())
            .flex_none()
            .size(px(AVATAR))
            .child(
                // Rounded on the image itself: GPUI clips children to
                // rectangles only.
                img(ImageSource::Render(image))
                    .size_full()
                    .rounded_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element()
    }

    /// The paste field, for tests.
    #[must_use]
    pub fn field(&self) -> &Entity<TextField> {
        &self.field
    }

    /// Hands the pasted text to the account flow and wipes the field.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let pasted = zeroize::Zeroizing::new(self.field.read(cx).text().to_owned());
        if pasted.trim().is_empty() {
            return;
        }
        self.account.update(cx, |a, cx| a.paste(&pasted, cx));
        self.field.update(cx, TextField::clear);
    }

    fn connect_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let (a, b) = (self.account.clone(), self.account.clone());
        div()
            .flex()
            .flex_wrap()
            .gap(theme.spacing.sm)
            .child(primary_button(
                "login-connect",
                cx.t("login-connect"),
                cx,
                move |_, _, cx| a.update(cx, |a, cx| a.connect(LoginFlow::Redirect, cx)),
            ))
            .child(ghost_button(
                "login-use-code",
                cx.t("login-use-code"),
                cx,
                move |_, _, cx| b.update(cx, |a, cx| a.connect(LoginFlow::Pin, cx)),
            ))
    }

    fn waiting(&self, flow: LoginFlow, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let (cancel, other, submit) = (
            self.account.clone(),
            self.account.clone(),
            cx.entity().downgrade(),
        );
        let (note, other_id, other_label, other_flow) = match flow {
            LoginFlow::Redirect => (
                "login-waiting",
                "login-use-code",
                "login-use-code",
                LoginFlow::Pin,
            ),
            LoginFlow::Pin => (
                "login-waiting-code",
                "login-open-again",
                "login-open-again",
                LoginFlow::Pin,
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap(theme.spacing.md)
            .child(header(
                badge(Icon::SignIn, cx),
                cx.t("login-waiting-title"),
                Some(cx.t(note)),
                cx,
            ))
            // The paste step, set apart on the window background.
            .child(
                div()
                    .p(px(14.0))
                    .rounded(theme.radii.lg)
                    .bg(theme.colors.background)
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.sm)
                    .child(div().flex_1().min_w(px(200.0)).child(self.field.clone()))
                    .child(primary_button(
                        "login-paste-submit",
                        cx.t("login-paste-submit"),
                        cx,
                        move |_, _, cx| {
                            let _ = submit.update(cx, LoginView::submit);
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(theme.spacing.sm)
                    .child(ghost_button(
                        other_id,
                        cx.t(other_label),
                        cx,
                        move |_, _, cx| other.update(cx, |a, cx| a.connect(other_flow, cx)),
                    ))
                    .child(ghost_button(
                        "login-cancel",
                        cx.t("dialog-cancel"),
                        cx,
                        move |_, _, cx| cancel.update(cx, Account::cancel),
                    )),
            )
    }

    /// The account as the prototype's card shows it: an avatar, "Signed in
    /// as …", where the sign-in is kept, and Sign out on the right.
    fn signed_in(
        &self,
        name: &str,
        picture: Option<&ImageUrl>,
        note: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let avatar = self.avatar(name, picture, cx);
        let theme = Theme::get(cx);
        let account = self.account.clone();
        let mut args = FluentArgs::new();
        args.set("name", name.to_owned());
        // Read-only: the app follows the account's own setting. Not on
        // the first-run step, where the panel only connects.
        let titles = self
            .services
            .read(cx)
            .account_title_language()
            .filter(|_| Prefs::settings(cx).first_run.is_none())
            .map(|language| {
                let mut args = FluentArgs::new();
                args.set("language", cx.t(title_language_label(language)).to_string());
                cx.t_args("login-title-language", &args)
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.spacing.lg)
            .child(
                div().flex_1().min_w(px(220.0)).child(header_lines(
                    avatar,
                    cx.t_args("login-signed-in", &args),
                    titles
                        .map(|titles| {
                            hint(titles, cx)
                                .debug_selector(|| "login-title-language".into())
                                .into_any_element()
                        })
                        .into_iter()
                        .chain(note.map(|note| note_line(cx.t(note), cx))),
                    cx,
                )),
            )
            .child(ghost_button(
                "login-sign-out",
                cx.t("login-sign-out"),
                cx,
                move |_, _, cx| account.update(cx, Account::sign_out),
            ))
    }

    fn busy(key: &'static str, cx: &mut Context<Self>) -> gpui::AnyElement {
        header(spinner(cx), cx.t(key), None, cx).into_any_element()
    }

    #[allow(clippy::too_many_lines)] // One arm per phase, each a small tree.
    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let phase = self.account.read(cx).phase().clone();
        let session = self.services.read(cx).status().session.clone();
        match phase {
            Phase::Waiting(flow) => self.waiting(flow, cx).into_any_element(),
            Phase::Checking => Self::busy("login-checking", cx),
            Phase::Saving => Self::busy("login-saving", cx),
            Phase::SigningOut => Self::busy("login-signing-out", cx),
            Phase::Confirm { name } => {
                // The initial only: the picture is fetched once the
                // account is confirmed.
                let avatar = initial(&name, cx);
                let theme = Theme::get(cx);
                let (yes, no) = (self.account.clone(), self.account.clone());
                let mut args = FluentArgs::new();
                args.set("name", name.clone());
                div()
                    .flex()
                    .flex_col()
                    .gap(theme.spacing.md)
                    .child(header(
                        avatar,
                        cx.t_args("login-confirm-question", &args),
                        None,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(theme.spacing.sm)
                            .child(primary_button(
                                "login-confirm",
                                cx.t("list-confirm"),
                                cx,
                                move |_, _, cx| {
                                    yes.update(cx, Account::confirm);
                                },
                            ))
                            .child(ghost_button(
                                "login-cancel",
                                cx.t("dialog-cancel"),
                                cx,
                                move |_, _, cx| {
                                    no.update(cx, Account::cancel);
                                },
                            )),
                    )
                    .into_any_element()
            }
            Phase::Idle | Phase::Done { .. } => {
                let note = match &phase {
                    Phase::Done { stored, .. } => store_note(stored),
                    _ => None,
                };
                // The session decides; a finished sign-in only fills in
                // the name until its first pass has run.
                match (session, phase) {
                    (SessionState::SignedIn { name, avatar }, _)
                    | (SessionState::Unknown, Phase::Done { name, avatar, .. }) => self
                        .signed_in(&name, avatar.as_ref(), note, cx)
                        .into_any_element(),
                    (SessionState::Unverified, _) => {
                        let theme = Theme::get(cx);
                        let account = self.account.clone();
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(theme.spacing.lg)
                            .child(div().flex_1().min_w(px(220.0)).child(header(
                                badge(Icon::Offline, cx),
                                cx.t("login-unverified-title"),
                                Some(cx.t("login-unverified")),
                                cx,
                            )))
                            .child(ghost_button(
                                "login-sign-out",
                                cx.t("login-sign-out"),
                                cx,
                                move |_, _, cx| {
                                    account.update(cx, Account::sign_out);
                                },
                            ))
                            .into_any_element()
                    }
                    (session, _) => {
                        let theme = Theme::get(cx);
                        let note = if session == SessionState::Expired {
                            "login-expired"
                        } else {
                            "login-signed-out"
                        };
                        div()
                            .flex()
                            .flex_col()
                            .gap(theme.spacing.lg)
                            .child(header(
                                badge(Icon::SignIn, cx),
                                cx.t("login-not-connected"),
                                Some(cx.t(note)),
                                cx,
                            ))
                            .child(self.connect_buttons(cx))
                            .into_any_element()
                    }
                }
            }
        }
    }
}

/// The 48 px circle on the left of the account card.
const AVATAR: f32 = 48.0;

/// The account's initial on a colour picked from the name: its avatar
/// when it has no profile picture, or it has not loaded.
fn initial(name: &str, cx: &gpui::App) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    let (from, to) = super::cover::palette_for(name);
    let initial: String = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or_else(String::new, |c| c.to_uppercase().collect());
    div()
        .debug_selector(|| "login-avatar-letter".into())
        .flex_none()
        .size(px(AVATAR))
        .rounded_full()
        .bg(gpui::linear_gradient(
            135.0,
            gpui::linear_color_stop(from, 0.0),
            gpui::linear_color_stop(to, 1.0),
        ))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(20.0))
        .font_weight(theme.weights.heavy)
        .text_color(theme.colors.text)
        .child(initial)
        .into_any_element()
}

/// An icon in the avatar's place, for the states with no account yet.
fn badge(which: Icon, cx: &gpui::App) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    div()
        .flex_none()
        .size(px(AVATAR))
        .rounded_full()
        .bg(theme.colors.surface_raised)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(which, 22.0, theme.colors.text_sub))
        .into_any_element()
}

/// A turning ring in the avatar's place while the tracker is asked; still
/// under reduced motion.
pub(super) fn spinner(cx: &gpui::App) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    let ring = icon(Icon::Refresh, 22.0, theme.colors.accent);
    let ring = if cx.reduce_motion() {
        ring.into_any_element()
    } else {
        ring.with_animation(
            "login-spinner",
            gpui::Animation::new(std::time::Duration::from_millis(1200)).repeat(),
            |svg, t| svg.with_transformation(gpui::Transformation::rotate(gpui::percentage(t))),
        )
        .into_any_element()
    };
    div()
        .debug_selector(|| "login-busy".into())
        .flex_none()
        .size(px(AVATAR))
        .rounded_full()
        .bg(theme.colors.surface_raised)
        .flex()
        .items_center()
        .justify_center()
        .child(ring)
        .into_any_element()
}

/// The card's head: `lead` (an avatar or an icon), a bold line and an
/// optional muted one under it.
fn header(
    lead: gpui::AnyElement,
    title: SharedString,
    detail: Option<SharedString>,
    cx: &gpui::App,
) -> impl IntoElement {
    header_lines(lead, title, detail.map(|text| note_line(text, cx)), cx)
}

/// What to say about where the token is kept, as a line of the card's
/// head.
fn note_line(text: SharedString, cx: &gpui::App) -> gpui::AnyElement {
    hint(text, cx)
        .debug_selector(|| "login-store-note".into())
        .into_any_element()
}

/// [`header`] with any muted `lines` under the bold one.
fn header_lines(
    lead: gpui::AnyElement,
    title: SharedString,
    lines: impl IntoIterator<Item = gpui::AnyElement>,
    cx: &gpui::App,
) -> impl IntoElement {
    let theme = Theme::get(cx);
    div()
        .flex()
        .items_center()
        .gap(theme.spacing.lg)
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(theme.text.base)
                        .font_weight(theme.weights.bold)
                        .line_height(relative(theme.line.card))
                        .text_color(theme.colors.text)
                        .child(title),
                )
                .children(lines),
        )
}

/// The login screen: the account card under its heading, centred in the
/// window at any size, scrolling when the window is too short for it.
pub fn screen(login: &Entity<LoginView>, cx: &gpui::App) -> gpui::AnyElement {
    let theme = Theme::get(cx);
    let scroll = login.read(cx).scroll.clone();
    let page = div()
        .id("login-screen")
        .debug_selector(|| "login-screen".into())
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .child(
            div()
                .min_h_full()
                .w_full()
                .px(theme.layout.page_pad.0)
                .py(px(48.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "login-screen-card".into())
                        .w_full()
                        .max_w(px(560.0))
                        .flex()
                        .flex_col()
                        .gap(theme.spacing.lg)
                        .child(super::headline(cx.t("login-title"), cx))
                        .child(hint(cx.t("login-pitch"), cx))
                        .child(login.clone()),
                ),
        );
    super::scrollbar::scrollbar("login-screen", &scroll, page).into_any_element()
}

/// The message id naming `language`.
fn title_language_label(language: TitleLanguage) -> &'static str {
    match language {
        TitleLanguage::English => "title-language-english",
        TitleLanguage::Romaji => "title-language-romaji",
        TitleLanguage::Native => "title-language-native",
    }
}

/// What to say about where a new token went: nothing when it is in the
/// secret store.
fn store_note(stored: &StoreStatus) -> Option<&'static str> {
    match stored {
        StoreStatus::Persistent => None,
        StoreStatus::MemoryOnly(Unavailable::NoService) => Some("login-memory-only"),
        // The store is there but refused: an older token may still be in
        // it, and would load at the next start.
        StoreStatus::MemoryOnly(Unavailable::Locked | Unavailable::Failed(_)) => {
            Some("login-not-saved")
        }
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx).clone();
        let c = theme.colors;
        let problem: Option<SharedString> =
            self.account.read(cx).problem().map(|p| problem_text(p, cx));
        let account = self.account.clone();
        div()
            .debug_selector(|| "login-card".into())
            .w_full()
            .p(px(18.0))
            .rounded(theme.radii.xl)
            .bg(c.surface)
            .flex()
            .flex_col()
            .gap(theme.spacing.lg)
            .child(self.body(cx))
            .when_some(problem, |d, text| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(theme.spacing.md)
                        .p(theme.spacing.md)
                        .rounded(theme.radii.lg)
                        .bg(c.error_fill)
                        .border_1()
                        .border_color(c.error_border)
                        .child(icon(Icon::Alert, 18.0, c.error))
                        .child(
                            div()
                                .debug_selector(|| "login-problem".into())
                                .flex_1()
                                .min_w(px(160.0))
                                .text_size(theme.text.caption)
                                .line_height(relative(theme.line.base))
                                .text_color(c.error)
                                .child(text),
                        )
                        .child(ghost_button(
                            "login-dismiss",
                            cx.t("notice-dismiss"),
                            cx,
                            move |_, _, cx| {
                                account.update(cx, Account::dismiss);
                            },
                        )),
                )
            })
    }
}

use gpui::InteractiveElement as _;

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::links::LinkInbox;

    struct Screen(Entity<LoginView>);

    impl Render for Screen {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(screen(&self.0, cx))
        }
    }

    fn open(cx: &mut TestAppContext) -> &mut VisualTestContext {
        crate::ui::library::tests::init(cx);
        let services = cx.new(|_| Services::detached());
        let (_, cx) = cx.add_window_view(move |_, cx| {
            let inbox = cx.new(|_| LinkInbox::default());
            let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
            Screen(cx.new(|cx| LoginView::new(account, services, cx)))
        });
        cx
    }

    fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    #[gpui::test]
    fn the_login_screen_is_centred_at_any_size(cx: &mut TestAppContext) {
        let cx = open(cx);
        for (w, h) in [
            (2560.0, 1440.0),
            (1280.0, 700.0),
            (880.0, 600.0),
            (400.0, 600.0),
        ] {
            cx.simulate_resize(size(px(w), px(h)));
            let card = drawn(cx, "login-screen-card");
            assert!(card.size.width <= px(560.5), "{w}: {card:?}");
            let (left, right) = (card.left(), px(w) - card.right());
            assert!((left - right).abs() <= px(1.0), "{w}: {left:?} {right:?}");
            let (top, bottom) = (card.top(), px(h) - card.bottom());
            assert!(
                (top - bottom).abs() <= px(1.0),
                "{w}x{h}: {top:?} {bottom:?}"
            );
            for inner in ["login-card", "login-connect", "login-use-code"] {
                let b = drawn(cx, inner);
                assert!(
                    b.left() >= card.left() - px(0.5) && b.right() <= card.right() + px(0.5),
                    "{w}: {inner} {b:?} leaves {card:?}"
                );
            }
        }
    }

    /// Serves a generated picture for `good/…` addresses and fails every
    /// other one, noting each address asked for.
    #[derive(Default)]
    struct Pictures(std::sync::Mutex<Vec<ImageUrl>>);

    impl crate::services::covers::CoverFetch for Pictures {
        fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(url.clone());
            if url.path().starts_with("/good/") {
                Ok(crate::images::decode::tests::png(96, 64))
            } else {
                Err("fictional failure".into())
            }
        }
    }

    /// The account card with its pictures loaded through an image cache,
    /// and the services whose session it shows.
    fn with_pictures(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Services>,
        Entity<LoginView>,
        std::sync::Arc<Pictures>,
        &mut VisualTestContext,
    ) {
        crate::ui::library::tests::init(cx);
        let pictures = std::sync::Arc::new(Pictures::default());
        let fetch: std::sync::Arc<dyn crate::services::covers::CoverFetch> = pictures.clone();
        cx.update(|cx| cx.set_global(crate::services::covers::Covers::with(fetch)));
        let services = cx.new(|_| Services::detached());
        let images = cx.new(|_| ImageCache::new(16 * 1024 * 1024));
        let s = services.clone();
        let (screen, cx) = cx.add_window_view(move |_, cx| {
            let inbox = cx.new(|_| LinkInbox::default());
            let account = cx.new(|cx| Account::new(s.clone(), &inbox, cx));
            Screen(cx.new(|cx| LoginView::new(account, s, cx).with_images(images, cx)))
        });
        let login = screen.read_with(cx, |screen, _| screen.0.clone());
        (services, login, pictures, cx)
    }

    fn set_session(services: &Entity<Services>, session: SessionState, cx: &mut VisualTestContext) {
        use crate::services::{sync::SyncStatus, worker::Event};
        services.update(cx, |s, cx| {
            s.apply(
                Event::Status(SyncStatus {
                    session,
                    ..SyncStatus::default()
                }),
                cx,
            );
        });
    }

    fn signed_in(avatar: Option<ImageUrl>) -> SessionState {
        SessionState::SignedIn {
            name: "example-reader".into(),
            avatar,
        }
    }

    #[gpui::test]
    fn the_card_shows_the_accounts_picture_in_the_initials_circle(cx: &mut TestAppContext) {
        let (services, _, pictures, cx) = with_pictures(cx);
        let good = cover::testing::url("good/avatar.png");
        set_session(&services, signed_in(Some(good.clone())), cx);
        let picture = drawn(cx, "login-avatar-image");
        assert!(pictures.0.lock().unwrap().contains(&good));
        assert!(
            cx.debug_bounds("login-avatar-letter").is_none(),
            "the picture replaces the initial"
        );
        assert_eq!(picture.size, size(px(AVATAR), px(AVATAR)));

        // Without a picture, the initial, in the very same place.
        set_session(&services, signed_in(None), cx);
        let letter = drawn(cx, "login-avatar-letter");
        assert!(cx.debug_bounds("login-avatar-image").is_none());
        assert_eq!(letter, picture, "no layout shift between the two");

        // A new picture with the session's next check shows.
        let other = cover::testing::url("good/other.png");
        set_session(&services, signed_in(Some(other.clone())), cx);
        assert_eq!(drawn(cx, "login-avatar-image"), picture);
        assert!(pictures.0.lock().unwrap().contains(&other));

        // Signed out: no account, no picture.
        set_session(&services, SessionState::SignedOut, cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("login-avatar-image").is_none());
        assert!(cx.debug_bounds("login-avatar-letter").is_none());
    }

    /// The picture finishes loading after the card was drawn with the
    /// initial: the card is told, and draws it without any other change.
    #[gpui::test]
    fn a_picture_that_loads_later_replaces_the_initial(cx: &mut TestAppContext) {
        let (services, login, _, cx) = with_pictures(cx);
        set_session(
            &services,
            signed_in(Some(cover::testing::url("good/late.png"))),
            cx,
        );
        // Drawn before the load had a chance to run: the initial.
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(cx.debug_bounds("login-avatar-letter").is_some());
        assert!(cx.debug_bounds("login-avatar-image").is_none());
        let told = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = told.clone();
        let _watch = cx.update(|_, cx| cx.observe(&login, move |_, _| count.set(count.get() + 1)));
        cx.run_until_parked();
        assert!(told.get() > 0, "the finished load re-renders the card");
        drawn(cx, "login-avatar-image");
        assert!(cx.debug_bounds("login-avatar-letter").is_none());
    }

    #[gpui::test]
    fn a_picture_that_does_not_load_leaves_the_initial(cx: &mut TestAppContext) {
        let (services, _, pictures, cx) = with_pictures(cx);
        let bad = cover::testing::url("bad/avatar.png");
        set_session(&services, signed_in(Some(bad.clone())), cx);
        drawn(cx, "login-avatar-letter");
        assert!(pictures.0.lock().unwrap().contains(&bad), "it was tried");
        assert!(cx.debug_bounds("login-avatar-image").is_none());
    }

    #[test]
    fn a_refused_save_is_told_apart_from_no_store() {
        assert_eq!(store_note(&StoreStatus::Persistent), None);
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::NoService)),
            Some("login-memory-only")
        );
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::Locked)),
            Some("login-not-saved")
        );
        assert_eq!(
            store_note(&StoreStatus::MemoryOnly(Unavailable::Failed(
                "broken".into()
            ))),
            Some("login-not-saved")
        );
    }
}
