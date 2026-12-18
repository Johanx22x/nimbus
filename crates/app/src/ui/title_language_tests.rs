// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every screen that shows tracker titles redraws when the account's
//! title language changes. Screens are cached views: one that is not told
//! would keep the titles of the order before.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{AppContext, Entity, IntoElement, Render, TestAppContext, VisualTestContext};
use tracker::{ListEntry, ListStatus, MediaKind as RKind, TitleLanguage, fake};

use crate::{
    images::ImageCache,
    services::{
        Services, model::RemoteSnapshot, search::FixedSearch, upstream::Upstream, worker::Event,
    },
    ui::{
        discover::DiscoverView, home::HomeView, library::LibraryView, palette::Palette,
        remote_work::RemoteWorkView, schedule::ScheduleView, work::WorkView,
    },
};

struct Blank;

impl Render for Blank {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        gpui::Empty
    }
}

fn entry() -> ListEntry {
    let mut e = fake::entry(RKind::Anime, 1, "Rantan Atorasu", ListStatus::Current, 3);
    e.media.title.english = Some("Lantern Atlas".into());
    e.media.title.native = Some("ランタン".into());
    e
}

fn lists(language: TitleLanguage) -> Event {
    Event::Remote(Arc::new(RemoteSnapshot {
        entries: vec![entry()],
        title_language: Some(language),
        ..RemoteSnapshot::default()
    }))
}

/// Counts the times `view` notifies, which is when its cached view
/// draws again.
fn notifies<V: 'static>(view: &Entity<V>, cx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let n = Rc::new(Cell::new(0));
    let seen = Rc::clone(&n);
    cx.update(|_, cx| {
        cx.observe(view, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    n
}

#[gpui::test]
fn every_screen_with_titles_redraws_when_the_language_changes(cx: &mut TestAppContext) {
    crate::ui::library::tests::init(cx);
    cx.update(|cx| {
        cx.set_global(Upstream {
            search: Arc::new(FixedSearch::new(Vec::new())),
            ..Upstream::default()
        });
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let services = cx.new(|_| Services::detached());
    services.update(cx, |s, cx| s.apply(lists(TitleLanguage::English), cx));
    let (_, cx) = cx.add_window_view(|_, _| Blank);
    let s = services.clone();
    let i = images.clone();
    let (library, home, schedule, discover, work, remote_work, palette) =
        cx.update(|window, cx| {
            (
                cx.new(|cx| LibraryView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| HomeView::new(s.clone(), i.clone(), window, cx)),
                cx.new(|cx| ScheduleView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| DiscoverView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| WorkView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| RemoteWorkView::new(s.clone(), i.clone(), cx)),
                cx.new(|cx| Palette::new(&s, window, cx)),
            )
        });
    // Hidden screens catch up when shown; these two are on screen.
    schedule.update(cx, |v, cx| v.set_visible(true, cx));
    discover.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();
    let palette_title = |cx: &mut VisualTestContext| {
        palette.read_with(cx, |p, _| p.item(0).map(|i| i.title.clone()))
    };
    assert_eq!(palette_title(cx).as_deref(), Some("Lantern Atlas"));

    let counts = [
        ("library", notifies(&library, cx)),
        ("home", notifies(&home, cx)),
        ("schedule", notifies(&schedule, cx)),
        ("discover", notifies(&discover, cx)),
        ("work", notifies(&work, cx)),
        ("remote work", notifies(&remote_work, cx)),
        ("palette", notifies(&palette, cx)),
    ];
    services.update(cx, |s, cx| s.apply(lists(TitleLanguage::Native), cx));
    cx.run_until_parked();
    for (name, n) in &counts {
        assert!(n.get() > 0, "{name} did not redraw");
    }
    assert_eq!(
        services.read_with(cx, |s, _| s.title_language()),
        TitleLanguage::Native
    );
    assert_eq!(palette_title(cx).as_deref(), Some("ランタン"));
}

/// The account panel says where the order comes from, read-only, and
/// only when the account named a language.
#[gpui::test]
fn the_account_panel_names_the_accounts_title_language(cx: &mut TestAppContext) {
    use crate::{
        account::Account,
        links::LinkInbox,
        prefs::Prefs,
        services::{session::SessionState, sync::SyncStatus},
        ui::login::LoginView,
    };
    crate::ui::library::tests::init(cx);
    let services = cx.new(|_| Services::detached());
    services.update(cx, |s, cx| {
        s.apply(
            Event::Status(SyncStatus {
                session: SessionState::SignedIn {
                    name: "example-reader".into(),
                },
                ..SyncStatus::default()
            }),
            cx,
        );
        s.apply(lists(TitleLanguage::Native), cx);
    });
    let s = services.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(s.clone(), &inbox, cx));
        LoginView::new(account, s, cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_some());

    // Not on the first-run step.
    cx.update(|_, cx| {
        Prefs::update(cx, |s| {
            s.first_run = Some(crate::settings::FirstRunStep::Tracker);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_none());
    cx.update(|_, cx| Prefs::update(cx, |s| s.first_run = None));
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_some());

    // An account that does not say: nothing to name.
    services.update(cx, |s, cx| {
        s.apply(
            Event::Remote(Arc::new(RemoteSnapshot {
                entries: vec![entry()],
                ..RemoteSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("login-title-language").is_none());
}
