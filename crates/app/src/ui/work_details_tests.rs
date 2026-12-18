// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tracker work page's sections, drawn as the root draws them: a
//! cached view beside the sidebar. Every title, name and id is fictional.

use std::sync::{Arc, Mutex};

use gpui::{
    AnyView, AppContext as _, Bounds, Context, Entity, IntoElement, Render, StyleRefinement,
    TestAppContext, VisualTestContext, Window, div, px,
};
use tracker::{
    CharacterCredit, CharacterRole, EpisodeInfo, Error, ImageUrl, ListStatus, MediaFormat,
    MediaKind, NextAiring, PartialDate, Person, RankKind, RankScope, Ranking, RelatedWork,
    Relation, RemoteId, Season, StaffCredit, Trailer, VoiceCredit, WorkFacts, WorkTag,
    fake::WorkPage, sync::WorkKey as RemoteKey,
};

use super::*;
use crate::{
    images::ImageCache,
    services::{
        Services,
        catalog::{Catalog, Job, Runner, inline_runner, tests::session},
        fake_catalog::{self, CatalogFake, IMAGE_HOST},
        session::SharedSession,
    },
    ui::remote_work::{PageState, RemoteWorkView},
};

/// 2031-06-01, the tests' "now".
pub(crate) const NOW: u64 = 1_937_779_200;

fn person(id: u64, name: &str) -> Person {
    Person {
        id,
        name: name.into(),
        native: None,
        image: ImageUrl::parse(&format!("https://{IMAGE_HOST}/p/{id}.png"), &[IMAGE_HOST]),
    }
}

fn card(id: u64, kind: MediaKind, title: &str) -> tracker::MediaCard {
    card_of(id, kind, title, false)
}

fn card_of(id: u64, kind: MediaKind, title: &str, adult: bool) -> tracker::MediaCard {
    let fake = CatalogFake::new();
    fake.put_work(kind, id, title, adult);
    fake.details(id).card
}

pub(crate) fn page(kind: MediaKind) -> WorkPage {
    let tag = |name: &str, percent, spoiler| WorkTag {
        name: name.into(),
        percent,
        spoiler,
    };
    WorkPage {
        facts: WorkFacts {
            duration: Some(24),
            source: Some(tracker::SourceMaterial::Manga),
            mean_score: Some(85),
            popularity: Some(124_792),
            favourites: Some(3548),
            studios: vec!["Hillside Works".into()],
            producers: vec!["Mizuhara Film".into()],
            rankings: vec![Ranking {
                rank: 75,
                kind: RankKind::Rated,
                scope: RankScope::AllTime,
            }],
            tags: vec![
                tag("Coming of Age", 94, false),
                tag("Kites", 88, false),
                tag("Moving Away", 58, true),
            ],
            related: vec![RelatedWork {
                relation: Relation::Source,
                card: card(51, MediaKind::Manga, "Paper Wind"),
            }],
            recommendations: vec![card(61, MediaKind::Anime, "Harbor Bells")],
            trailer: Some(Trailer {
                url: "https://video.example.test/watch/abc".into(),
                thumbnail: None,
            }),
        },
        characters: (1..=30)
            .map(|i| CharacterCredit {
                character: person(i, &format!("Character {i}")),
                role: Some(if i < 3 {
                    CharacterRole::Main
                } else {
                    CharacterRole::Supporting
                }),
                voice: (kind == MediaKind::Anime).then(|| VoiceCredit {
                    actor: person(100 + i, &format!("Voice {i}")),
                    language: Some("Japanese".into()),
                }),
            })
            .collect(),
        staff: (1..=5)
            .map(|i| StaffCredit {
                person: person(200 + i, &format!("Staff {i}")),
                role: Some("Director".into()),
            })
            .collect(),
        episodes: (1..=12)
            .map(|n| EpisodeInfo {
                number: n,
                title: (n <= 2).then(|| format!("Title {n}")),
                airing_at: Some(NOW - 7 * 86_400 * 8 + u64::from(n) * 7 * 86_400),
            })
            .collect(),
        adult: false,
    }
}

/// A fake with an airing anime (id 1) and a manga (id 2), both full.
pub(crate) fn fake() -> Arc<CatalogFake> {
    let fake = fake_catalog::shared();
    fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
    fake.put_work(MediaKind::Manga, 2, "Ember Library", false);
    fake.put_page(1, page(MediaKind::Anime));
    fake.put_page(2, page(MediaKind::Manga));
    fake.edit_work(1, |d| {
        d.card.format = Some(MediaFormat::Tv);
        d.card.season = Some(Season::Spring);
        d.card.season_year = Some(2031);
        d.card.next_airing = Some(NextAiring {
            episode: 9,
            airing_at: NOW + 2 * 86_400 + 5 * 3600,
        });
        d.started = Some(PartialDate {
            year: Some(2031),
            month: Some(4),
            day: Some(3),
        });
        d.list_entry = Some(tracker::fake::entry(
            MediaKind::Anime,
            1,
            "Kite Season",
            ListStatus::Current,
            7,
        ));
    });
    fake.edit_work(2, |d| {
        d.card.format = Some(MediaFormat::Manga);
        d.list_entry = Some(tracker::fake::entry(
            MediaKind::Manga,
            2,
            "Ember Library",
            ListStatus::Current,
            10,
        ));
    });
    fake
}

pub(crate) fn key(kind: MediaKind, id: u64) -> RemoteKey {
    RemoteKey {
        kind,
        id: RemoteId(id),
    }
}

/// The screen as the root draws it: a cached view beside a sidebar.
pub(crate) struct Host {
    pub(crate) left: Pixels,
    pub(crate) screen: AnyView,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut style = StyleRefinement::default();
        style = style.size_full();
        div()
            .size_full()
            .flex()
            .child(div().flex_none().w(self.left).h_full())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.screen.clone().cached(style)),
            )
    }
}

struct Rig<'a> {
    view: Entity<RemoteWorkView>,
    left: Pixels,
    right: Pixels,
    cx: &'a mut VisualTestContext,
}

impl Rig<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(selector)
    }

    fn has(&mut self, selector: &'static str) -> bool {
        self.bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        let b = self
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"));
        self.cx.simulate_click(b.center(), gpui::Modifiers::none());
        self.draw();
    }

    fn sections(&mut self) -> Sections {
        self.view
            .read_with(self.cx, |v, _| v.sections().cloned())
            .expect("sections")
    }
}

/// The page over `fake` in a window `w` × `h`, with `open` open, its
/// reads run on `runner`, signed in without adult works.
fn rig_with<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    runner: Runner,
    w: f32,
    h: f32,
    open: RemoteKey,
) -> Rig<'a> {
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    rig_in(cx, fake, shared, runner, (w, h), open)
}

/// [`rig_with`] under a session the test changes.
fn rig_in<'a>(
    cx: &'a mut TestAppContext,
    fake: &Arc<CatalogFake>,
    shared: SharedSession,
    runner: Runner,
    (w, h): (f32, f32),
    open: RemoteKey,
) -> Rig<'a> {
    let c = Arc::new(Catalog::new(fake.clone(), shared, runner, Arc::new(|| {})));
    rig_over(cx, c, None, (w, h), open)
}

/// The page over `catalog` in a window `w` × `h`, with `open` open, and
/// the lists `lists` synced, if any.
fn rig_over(
    cx: &mut TestAppContext,
    catalog: Arc<Catalog>,
    lists: Option<crate::services::model::RemoteSnapshot>,
    (w, h): (f32, f32),
    open: RemoteKey,
) -> Rig<'_> {
    crate::ui::library::tests::init(cx);
    let services = cx.new(|_| Services::detached());
    services.update(cx, |s, cx| {
        s.set_catalog(catalog);
        if let Some(lists) = lists {
            s.apply(crate::services::worker::Event::Remote(Arc::new(lists)), cx);
        }
    });
    let images = cx.new(|_| ImageCache::new(1024 * 1024));
    let view = cx.new(|cx| {
        let mut v = RemoteWorkView::new(services, images, cx);
        v.set_now(NOW);
        v
    });
    let theme = crate::theme::Theme::shelf_dark("sans-serif".into());
    let left = crate::ui::sidebar::width_at(px(w), &theme);
    let screen: AnyView = view.clone().into();
    let (_, cx) = cx.add_window_view(move |_, _| Host { left, screen });
    cx.simulate_resize(gpui::size(px(w), px(h)));
    view.update(cx, |v, cx| v.open(open, "Discover".into(), cx));
    let mut rig = Rig {
        view,
        left,
        right: px(w),
        cx,
    };
    rig.draw();
    rig
}

fn rig(cx: &mut TestAppContext, w: f32, h: f32, open: RemoteKey) -> (Rig<'_>, Arc<CatalogFake>) {
    let fake = fake();
    let rig = rig_with(cx, &fake, inline_runner(), w, h, open);
    (rig, fake)
}

const PARTS: [&str; 9] = [
    "work-tabs",
    "work-side",
    "work-facts",
    "work-tags",
    "work-countdown",
    "work-related",
    "work-characters",
    "work-staff",
    "work-trailer",
];

#[gpui::test]
fn on_a_wide_window_everything_is_centred_in_the_content_box(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 2560.0, 1440.0, key(MediaKind::Anime, 1));
    let banner = rig.bounds("work-banner").expect("the banner");
    assert!(
        (banner.size.width - px(1500.0)).abs() < px(1.0),
        "{banner:?}"
    );
    let margins = (banner.left() - rig.left, rig.right - banner.right());
    assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
    for selector in PARTS.iter().chain(&["work-recommendations"]) {
        let b = rig
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} drawn"));
        assert!(
            b.left() >= banner.left() - px(0.5) && b.right() <= banner.right() + px(0.5),
            "{selector}: {b:?} outside {banner:?}"
        );
    }
    // The side panel is 260 px, left of the sections, level with them.
    let side = rig.bounds("work-side").unwrap();
    let related = rig.bounds("work-related").unwrap();
    assert!((side.size.width - px(remote_work::SIDE_PANEL)).abs() < px(1.0));
    assert!(side.right() <= related.left(), "{side:?} {related:?}");
    // Six covers across the related works, as designed.
    assert!(rig.has("work-related-0"));
    assert_eq!(
        cover_cols(main_width(
            px(1500.0),
            &crate::theme::Theme::shelf_dark("x".into())
        )),
        6
    );
}

#[gpui::test]
fn at_the_minimum_window_nothing_overflows_and_the_panel_goes_under(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 880.0, 600.0, key(MediaKind::Anime, 1));
    let (left, right) = (rig.left, rig.right);
    for selector in PARTS
        .iter()
        .chain(&["work-character-0", "work-staff-0", "work-trailer-open"])
    {
        let b = rig
            .bounds(selector)
            .unwrap_or_else(|| panic!("{selector} drawn"));
        assert!(
            b.left() >= left - px(0.5) && b.right() <= right + px(0.5),
            "{selector}: {b:?} past {left:?}..{right:?}"
        );
    }
    let side = rig.bounds("work-side").unwrap();
    let staff = rig.bounds("work-staff").unwrap();
    assert!(side.top() >= staff.bottom(), "{side:?} under {staff:?}");
}

#[gpui::test]
fn the_tabs_switch_what_the_cached_view_draws(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    assert!(rig.has("work-related") && !rig.has("work-episodes"));
    assert_eq!(
        fake.count("episodes"),
        0,
        "episodes are read when their tab opens"
    );
    rig.click("work-tab-episodes");
    assert!(rig.has("work-episodes"), "the tab redraws the cached view");
    assert!(!rig.has("work-related"));
    assert_eq!(fake.count("episodes"), 1);
    // Watched up to 7; 8 is next; 9 has not aired yet.
    assert!(rig.has("work-row-1") && rig.has("work-row-12"));
    assert!(rig.has("work-row-state-7") && rig.has("work-row-state-8"));
    assert!(rig.has("work-row-state-9") && rig.has("work-row-state-12"));
    // Back to the overview: drawn from what was kept, nothing read again.
    rig.click("work-tab-overview");
    assert!(rig.has("work-related"));
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("episodes"), 1);
    assert_eq!(fake.count("facts"), 1);
}

#[gpui::test]
fn view_all_opens_the_characters_tab_and_more_pages_follow(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    // Six on the overview, of the thirty.
    assert!(rig.has("work-character-5") && !rig.has("work-character-6"));
    rig.click("work-view-all-characters");
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.tab()), Tab::Characters);
    assert!(rig.has("work-all-characters") && rig.has("work-character-23"));
    assert!(!rig.has("work-character-24"));
    rig.click("work-more-characters");
    assert_eq!(fake.count("characters"), 2);
    assert!(rig.has("work-character-29"));
    assert!(!rig.has("work-more-characters"), "no page after the last");
    assert_eq!(rig.sections().characters.items.len(), 30);
}

#[gpui::test]
fn show_more_asks_once_while_a_page_is_loading(cx: &mut TestAppContext) {
    let fake = fake();
    let (jobs, runner) = held();
    let mut rig = rig_with(cx, &fake, runner, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    run_held(&jobs, &mut rig);
    run_held(&jobs, &mut rig);
    rig.click("work-view-all-characters");
    rig.click("work-more-characters");
    assert_eq!(rig.sections().characters.state, Load::Loading);
    assert!(rig.has("work-loading-characters") && !rig.has("work-more-characters"));
    // Asked for again while that page is under way: nothing new.
    rig.view
        .update(rig.cx, |v, cx| v.more(Part::Characters, cx));
    assert_eq!(jobs.lock().unwrap().len(), 1);
    assert_eq!(run_held(&jobs, &mut rig), 1);
    assert_eq!(fake.count("characters"), 2);
    assert_eq!(rig.sections().characters.items.len(), 30);
}

#[gpui::test]
fn spoiler_tags_show_only_when_asked_for(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    assert!(rig.has("work-tag-0") && !rig.has("work-tag-spoiler-2"));
    rig.click("work-spoilers");
    assert!(rig.has("work-tag-spoiler-2"), "the cached view redraws");
    rig.click("work-spoilers");
    assert!(!rig.has("work-tag-spoiler-2"));
    let c = crate::theme::Theme::shelf_dark("sans-serif".into()).colors;
    assert_eq!(tag_colors(true, &c), (c.error, c.error));
    assert_ne!(tag_colors(false, &c).0, c.error);
}

#[gpui::test]
fn a_manga_has_chapters_volumes_and_publication_dates(cx: &mut TestAppContext) {
    assert_eq!(
        Tab::Episodes.label(MediaKind::Manga),
        "remote-work-tab-chapters"
    );
    assert_eq!(
        Tab::Episodes.label(MediaKind::Anime),
        "remote-work-tab-episodes"
    );
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, key(MediaKind::Manga, 2));
    assert!(rig.has("work-fact-chapters"));
    assert!(!rig.has("work-fact-episodes") && !rig.has("work-fact-aired"));
    assert!(!rig.has("work-countdown"));
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("episodes"), 0, "a manga has no airing schedule");
    // 40 chapters, 10 read, the 11th next.
    assert!(rig.has("work-row-40") && rig.has("work-row-state-10") && rig.has("work-row-state-11"));
    assert!(!rig.has("work-row-state-12"));
    let label = rig
        .cx
        .update(|_, cx| cx.t(Tab::Episodes.label(MediaKind::Manga)).to_string());
    assert_eq!(label, "Chapters");
}

#[gpui::test]
fn facts_without_a_value_are_left_out(cx: &mut TestAppContext) {
    crate::ui::library::tests::init(cx);
    let fake = CatalogFake::new();
    fake.put_work(MediaKind::Anime, 3, "Moss Line", false);
    let d = fake.details(3);
    let keys = |f: Option<&WorkFacts>| {
        cx.update(|cx| {
            facts(&d, f, cx)
                .into_iter()
                .map(|r| r.key)
                .collect::<Vec<_>>()
        })
    };
    // The fake's work: counts, a status, genres and a romaji title only.
    assert_eq!(
        keys(None),
        vec!["episodes", "status", "average", "genres", "romaji"]
    );
    let some = WorkFacts {
        mean_score: Some(70),
        studios: vec!["A".into(), "B".into()],
        ..WorkFacts::default()
    };
    let rows = cx.update(|cx| facts(&d, Some(&some), cx));
    let studios = rows.iter().find(|r| r.key == "studio").unwrap();
    assert_eq!(studios.value, "A, B");
    assert_eq!(studios.label, "Studios");
    assert!(
        rows.iter()
            .all(|r| r.key != "producers" && r.key != "source")
    );
    // Grouped digits and partial dates.
    cx.update(|cx| {
        assert_eq!(grouped(124_792, cx), "124,792");
        assert_eq!(grouped(999, cx), "999");
        let d = |y, m, day| PartialDate {
            year: y,
            month: m,
            day,
        };
        assert_eq!(
            date_label(d(Some(2031), Some(4), Some(3)), cx).as_deref(),
            Some("3 Apr 2031")
        );
        assert_eq!(
            date_label(d(Some(2031), Some(4), None), cx).as_deref(),
            Some("Apr 2031")
        );
        assert_eq!(date_label(d(None, Some(4), Some(3)), cx), None);
        assert_eq!(wait_label(0, 2 * 86_400 + 5 * 3600, cx), "2 days, 5 hours");
        assert_eq!(wait_label(0, 90, cx), "1 minute");
    });
}

#[gpui::test]
fn a_section_that_fails_says_so_and_the_rest_stays(cx: &mut TestAppContext) {
    let fake = fake();
    let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
    let q = jobs.clone();
    let runner: Runner = Arc::new(move |job| q.lock().unwrap().push(job));
    let mut rig = rig_with(cx, &fake, runner, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    let run = |rig: &mut Rig<'_>| {
        loop {
            let queued = std::mem::take(&mut *jobs.lock().unwrap());
            if queued.is_empty() {
                break;
            }
            for job in queued {
                job();
            }
            rig.draw();
        }
    };
    // The page arrives; its sections are asked for, and draw skeletons.
    let first: Vec<Job> = std::mem::take(&mut *jobs.lock().unwrap());
    assert_eq!(first.len(), 1, "the page first, alone");
    for job in first {
        job();
    }
    rig.draw();
    assert!(rig.has("work-loading-facts") && rig.has("work-loading-characters"));
    // The facts read fails; the others do not.
    fake.fail_next(Error::Transport("offline".into()));
    run(&mut rig);
    assert!(rig.has("work-failed-facts"));
    assert!(rig.has("work-character-0") && rig.has("work-staff-0"));
    assert!(rig.has("work-facts"), "the page's own facts still show");
    let side = rig.bounds("work-side").expect("the side panel");
    let failed = rig.bounds("work-failed-facts").expect("the failure");
    assert!(side.contains(&failed.center()), "told in the side panel");
    // On every tab.
    rig.click("work-tab-staff");
    assert!(rig.has("work-failed-facts") && rig.has("work-retry-facts"));
    rig.click("work-retry-facts");
    run(&mut rig);
    assert!(!rig.has("work-failed-facts") && rig.has("work-tags"));
    rig.click("work-tab-overview");
    assert!(rig.has("work-related"));
}

#[gpui::test]
fn sections_are_read_only_while_the_page_is_shown(cx: &mut TestAppContext) {
    let fake = fake();
    let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
    let q = jobs.clone();
    let runner: Runner = Arc::new(move |job| q.lock().unwrap().push(job));
    let mut rig = rig_with(cx, &fake, runner, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    rig.view.update(rig.cx, |v, cx| v.set_visible(false, cx));
    for job in std::mem::take(&mut *jobs.lock().unwrap()) {
        job();
    }
    rig.draw();
    assert!(matches!(
        rig.view.read_with(rig.cx, |v, _| v.state().clone()),
        PageState::Ready(_)
    ));
    assert!(jobs.lock().unwrap().is_empty(), "nothing read while hidden");
    assert_eq!(fake.count("facts"), 0);
    rig.view.update(rig.cx, |v, cx| v.set_visible(true, cx));
    assert_eq!(jobs.lock().unwrap().len(), 3, "facts, characters and staff");
}

/// A runner that holds its jobs until the test runs them.
pub(crate) fn held() -> (Arc<Mutex<Vec<Job>>>, Runner) {
    let jobs: Arc<Mutex<Vec<Job>>> = Arc::default();
    let q = jobs.clone();
    (jobs, Arc::new(move |job| q.lock().unwrap().push(job)))
}

/// Runs the jobs held so far, not those they start.
fn run_held(jobs: &Mutex<Vec<Job>>, rig: &mut Rig<'_>) -> usize {
    let queued = std::mem::take(&mut *jobs.lock().unwrap());
    let n = queued.len();
    for job in queued {
        job();
    }
    rig.draw();
    n
}

/// The anime with one safe and one adult recommendation.
fn fake_with_adult() -> Arc<CatalogFake> {
    let fake = fake();
    let mut p = page(MediaKind::Anime);
    p.facts.recommendations = vec![
        card(61, MediaKind::Anime, "Harbor Bells"),
        card_of(71, MediaKind::Anime, "Velvet Hour", true),
    ];
    fake.put_page(1, p);
    fake
}

fn recommended(rig: &mut Rig<'_>) -> Option<Vec<u64>> {
    match rig.sections().facts {
        Load::Ready(f) => Some(f.recommendations.iter().map(|c| c.media.id.0).collect()),
        _ => None,
    }
}

#[gpui::test]
fn another_session_reads_the_sections_again(cx: &mut TestAppContext) {
    let fake = fake_with_adult();
    let shared = SharedSession::default();
    shared.set(Some(session(Some(true))));
    let anime = key(MediaKind::Anime, 1);
    let mut rig = rig_in(
        cx,
        &fake,
        shared.clone(),
        inline_runner(),
        (1600.0, 3200.0),
        anime,
    );
    assert_eq!(recommended(&mut rig), Some(vec![61, 71]));
    // The same account, now without adult works: nothing read before
    // is kept.
    shared.set(Some(session(None)));
    rig.view
        .update(rig.cx, |v, cx| v.open(anime, "Discover".into(), cx));
    rig.draw();
    assert_eq!(fake.count("facts"), 2, "read again");
    assert_eq!(fake.count("characters"), 2);
    assert_eq!(recommended(&mut rig), Some(vec![61]));
}

#[gpui::test]
fn a_section_read_under_another_session_is_not_shown(cx: &mut TestAppContext) {
    let fake = fake_with_adult();
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    let (jobs, runner) = held();
    let anime = key(MediaKind::Anime, 1);
    let mut rig = rig_in(cx, &fake, shared.clone(), runner, (1600.0, 3200.0), anime);
    assert_eq!(run_held(&jobs, &mut rig), 1, "the page");
    // The sections are asked for without adult works; the session lets
    // them in before the reads run.
    shared.set(Some(session(Some(true))));
    assert_eq!(run_held(&jobs, &mut rig), 3);
    assert_eq!(fake.count("facts"), 1);
    assert_eq!(rig.sections().facts, Load::Failed(Failure::Other));
    assert!(!rig.has("work-recommendations"));
}

#[gpui::test]
fn hiding_the_page_mid_read_reads_again_when_shown(cx: &mut TestAppContext) {
    let fake = fake();
    let (jobs, runner) = held();
    let mut rig = rig_with(cx, &fake, runner, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    assert_eq!(run_held(&jobs, &mut rig), 1, "the page");
    assert!(rig.has("work-loading-facts"));
    // Hidden while the three reads are under way; they finish unseen.
    rig.view.update(rig.cx, |v, cx| v.set_visible(false, cx));
    assert_eq!(run_held(&jobs, &mut rig), 3);
    assert_eq!(rig.sections().facts, Load::Idle, "not left loading");
    rig.view.update(rig.cx, |v, cx| v.set_visible(true, cx));
    assert_eq!(run_held(&jobs, &mut rig), 3, "asked for again");
    assert!(!rig.has("work-loading-facts") && !rig.has("work-loading-characters"));
    assert!(rig.has("work-related") && rig.has("work-character-0") && rig.has("work-staff-0"));
}

#[gpui::test]
fn coming_back_to_a_work_uses_what_was_read(cx: &mut TestAppContext) {
    let (mut rig, fake) = rig(cx, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    assert_eq!(fake.count("facts"), 1);
    rig.view.update(rig.cx, |v, cx| {
        v.open(key(MediaKind::Manga, 2), "Discover".into(), cx);
    });
    rig.draw();
    assert_eq!(fake.count("facts"), 2);
    rig.view.update(rig.cx, |v, cx| {
        v.open(key(MediaKind::Anime, 1), "Discover".into(), cx);
    });
    rig.draw();
    assert_eq!(fake.count("facts"), 2, "kept");
    assert_eq!(fake.count("characters"), 2);
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.tab()), Tab::Overview);
}

#[gpui::test]
fn the_trailer_opens_in_the_browser_and_related_works_open_their_page(cx: &mut TestAppContext) {
    let (mut rig, _) = rig(cx, 1600.0, 3200.0, key(MediaKind::Anime, 1));
    let routes: Arc<Mutex<Vec<crate::nav::Route>>> = Arc::default();
    let got = routes.clone();
    rig.cx.update(|_, cx| {
        cx.subscribe(
            &rig.view,
            move |_, super::Navigate(route): &super::Navigate, _| {
                got.lock().unwrap().push(*route);
            },
        )
        .detach();
    });
    rig.click("work-trailer-open");
    assert_eq!(
        rig.cx.opened_url().as_deref(),
        Some("https://video.example.test/watch/abc")
    );
    rig.click("work-related-0");
    assert_eq!(
        routes.lock().unwrap().as_slice(),
        &[crate::nav::Route::Work(crate::nav::WorkKey::Remote(key(
            MediaKind::Manga,
            51
        )))]
    );
}

#[test]
fn rows_follow_the_progress_and_the_airing_schedule() {
    let fake = fake();
    let d = fake.details(1);
    let info = page(MediaKind::Anime).episodes;
    let rows = rows(&d, Some(&info), NOW);
    assert_eq!(rows.len(), 12);
    let states: Vec<RowState> = rows.iter().map(|r| r.state).collect();
    assert_eq!(&states[..7], &[RowState::Done; 7]);
    assert_eq!(states[7], RowState::Next);
    assert!(states[8..].iter().all(|s| *s == RowState::NotAired));
    assert_eq!(rows[0].title.as_deref(), Some("Title 1"));
    assert_eq!(rows[2].title, None);
    // A second cour the tracker titles from 13: numbered as this work is.
    let cour: Vec<EpisodeInfo> = (13..=24)
        .map(|n| EpisodeInfo {
            number: n,
            title: Some(format!("Part {n}")),
            airing_at: None,
        })
        .collect();
    let rows = super::rows(&d, Some(&cour), NOW);
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0].title.as_deref(), Some("Part 13"));
    // Titles both within and past the count: those past it are left out.
    let mut mixed = cour.clone();
    mixed[0].number = 1;
    let rows = super::rows(&d, Some(&mixed), NOW);
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0].title.as_deref(), Some("Part 13"));
    assert!(rows[1..].iter().all(|r| r.title.is_none()));
    // An episode-0 title does not keep the others from being renumbered.
    let mut zero = cour.clone();
    zero.push(EpisodeInfo {
        number: 0,
        title: Some("Recap".into()),
        airing_at: None,
    });
    let rows = super::rows(&d, Some(&zero), NOW);
    assert_eq!(rows[0].title.as_deref(), Some("Part 13"));
    assert_eq!(rows[11].title.as_deref(), Some("Part 24"));
    // A later season titled from 15, with 13 and 14 missing: the offset
    // is not known, so the titles are left out rather than put 2 early.
    let gap: Vec<EpisodeInfo> = cour.iter().filter(|e| e.number >= 15).cloned().collect();
    let rows = super::rows(&d, Some(&gap), NOW);
    assert_eq!(rows.len(), 12);
    assert!(rows.iter().all(|r| r.title.is_none()), "{rows:?}");
    // A third cour, titled 25 to 36 with none missing: numbered 1 to 12.
    let third: Vec<EpisodeInfo> = cour
        .iter()
        .map(|e| EpisodeInfo {
            number: e.number + 12,
            title: Some(format!("Part {}", e.number + 12)),
            airing_at: None,
        })
        .collect();
    let rows = super::rows(&d, Some(&third), NOW);
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0].title.as_deref(), Some("Part 25"));
    assert_eq!(rows[11].title.as_deref(), Some("Part 36"));
    // With one missing, the offset is not known.
    let rows = super::rows(&d, Some(&third[1..]), NOW);
    assert!(rows.iter().all(|r| r.title.is_none()), "{rows:?}");
    // A schedule that goes on from 13 to 24: its titles keep its numbers.
    let mut continued = cour.clone();
    for e in &mut continued {
        e.airing_at = Some(NOW - 86_400 * u64::from(30 - e.number));
    }
    let rows = super::rows(&d, Some(&continued), NOW);
    assert_eq!(rows.len(), 24);
    assert_eq!(rows[12].title.as_deref(), Some("Part 13"));
    assert_eq!(rows[23].title.as_deref(), Some("Part 24"));
    assert!(rows[..12].iter().all(|r| r.title.is_none()));
    // A manga without a chapter count lists what was read.
    let manga = fake.details(2);
    let mut open_ended = manga.clone();
    open_ended.card.media.chapters = None;
    assert_eq!(super::rows(&open_ended, None, NOW).len(), 10);
    assert_eq!(super::rows_at(&open_ended, None, 14, NOW).len(), 14);
    // Without a count, a list or a schedule, nothing is known.
    let mut bare = d.clone();
    bare.card.media.episodes = None;
    bare.card.next_airing = None;
    bare.list_entry = None;
    assert_eq!(super::rows(&bare, None, NOW), Vec::new());
}

#[gpui::test]
fn a_long_runner_lists_every_episode_up_to_the_progress_and_the_latest(cx: &mut TestAppContext) {
    let fake = fake();
    let schedule = |from: u32, to: u32| {
        (from..=to)
            .map(|n| EpisodeInfo {
                number: n,
                title: None,
                airing_at: Some(NOW - 86_400 * u64::from(1300 - n)),
            })
            .collect::<Vec<_>>()
    };
    let mut p = page(MediaKind::Anime);
    // The tracker's latest 500 episodes; the count is not known.
    p.episodes = schedule(701, 1200);
    fake.put_page(1, p);
    fake.edit_work(1, |d| {
        d.card.media.episodes = None;
        d.card.next_airing = Some(NextAiring {
            episode: 1201,
            airing_at: NOW + 86_400,
        });
        if let Some(e) = d.list_entry.as_mut() {
            e.progress.count = 1080;
        }
    });
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        1600.0,
        3200.0,
        key(MediaKind::Anime, 1),
    );
    rig.click("work-tab-episodes");
    assert_eq!(fake.count("episodes"), 1);
    let Load::Ready(info) = rig.sections().episodes else {
        panic!("the schedule is read");
    };
    let d = fake.details(1);
    let all = rows(&d, Some(&info), NOW);
    assert_eq!(all.len(), 1200);
    assert_eq!(all[1079].state, RowState::Done);
    assert_eq!(all[1080].state, RowState::Next);
    assert!(all[1199].airing_at.is_some(), "the latest have their times");
    assert!(all[0].airing_at.is_none());
    // A schedule that ends before the progress still lists it all.
    let short = schedule(1, 500);
    assert_eq!(rows(&d, Some(&short), NOW).len(), 1200, "aired so far");
    let mut ahead = d.clone();
    ahead.card.next_airing = None;
    assert_eq!(rows(&ahead, Some(&short), NOW).len(), 1080, "the progress");
}

#[test]
fn cover_grids_keep_six_columns_until_they_get_narrow() {
    assert_eq!(cover_cols(px(1200.0)), 6);
    assert_eq!(cover_cols(px(500.0)), 4);
    assert_eq!(cover_cols(px(100.0)), 2);
}

#[test]
fn the_rows_shown_start_a_little_before_the_next_one() {
    let row = |number: u32, state| Row {
        number,
        title: None,
        airing_at: None,
        state,
    };
    let all: Vec<Row> = (1..=500)
        .map(|n| {
            row(
                n,
                if n <= 300 {
                    RowState::Done
                } else {
                    RowState::Open
                },
            )
        })
        .collect();
    assert_eq!(row_window(&all, 0, 100), (290, 390, 300));
    assert_eq!(row_window(&all, 100, 100), (190, 390, 300));
    // Near the start, as before: from the first.
    assert_eq!(row_window(&all[..5], 0, 100), (0, 5, 4));
    let fresh: Vec<Row> = (1..=500).map(|n| row(n, RowState::Open)).collect();
    assert_eq!(row_window(&fresh, 0, 100), (0, 100, 0));
}

#[gpui::test]
fn a_long_runner_opens_around_the_next_episode(cx: &mut TestAppContext) {
    let fake = fake();
    let mut p = page(MediaKind::Anime);
    p.episodes = (1..=1200)
        .map(|n| EpisodeInfo {
            number: n,
            title: None,
            airing_at: Some(NOW - 86_400 * u64::from(1300 - n)),
        })
        .collect();
    fake.put_page(1, p);
    fake.edit_work(1, |d| {
        d.card.media.episodes = None;
        d.card.next_airing = None;
        if let Some(e) = d.list_entry.as_mut() {
            e.progress.count = 1080;
        }
    });
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        1600.0,
        900.0,
        key(MediaKind::Anime, 1),
    );
    rig.click("work-tab-episodes");
    rig.draw();
    assert!(rig.has("work-row-1071") && rig.has("work-row-1081"));
    assert!(!rig.has("work-row-1070") && !rig.has("work-row-1"));
    let page = rig.bounds("remote-work").expect("the page");
    let next = rig.bounds("work-row-1081").expect("the next episode");
    assert!(
        next.top() >= page.top() && next.bottom() <= page.bottom(),
        "{next:?} in {page:?}"
    );
    // Back up to the button above them.
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll_handle());
    let button = rig.bounds("work-earlier-rows").expect("Show earlier");
    let y = scroll.offset().y + (page.top() + px(100.0) - button.top());
    scroll.set_offset(gpui::point(px(0.0), y.min(px(0.0))));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    rig.click("work-earlier-rows");
    assert!(rig.has("work-row-971") && !rig.has("work-row-970"));
}

/// The first row of the window whose top is inside the page, and its y.
fn top_row(rig: &mut Rig<'_>, rows: std::ops::RangeInclusive<u32>) -> (u32, Pixels) {
    let page = rig.bounds("remote-work").expect("the page");
    rows.filter_map(|n| {
        let id: &'static str = Box::leak(format!("work-row-{n}").into_boxed_str());
        rig.bounds(id).map(|b| (n, b.top()))
    })
    .find(|(_, top)| *top >= page.top())
    .expect("a row on screen")
}

/// A runner whose list stands at `progress` of 1200 aired episodes.
fn runner_at(cx: &mut TestAppContext, progress: u32) -> Rig<'_> {
    let fake = fake();
    let mut p = page(MediaKind::Anime);
    p.episodes = (1..=1200)
        .map(|n| EpisodeInfo {
            number: n,
            title: None,
            airing_at: Some(NOW - 86_400 * u64::from(1300 - n)),
        })
        .collect();
    fake.put_page(1, p);
    fake.edit_work(1, |d| {
        d.card.media.episodes = None;
        d.card.next_airing = None;
        if let Some(e) = d.list_entry.as_mut() {
            e.progress.count = progress;
        }
    });
    let mut rig = rig_with(
        cx,
        &fake,
        inline_runner(),
        1600.0,
        900.0,
        key(MediaKind::Anime, 1),
    );
    rig.click("work-tab-episodes");
    rig.draw();
    rig
}

/// Scrolls so the "Show earlier" button sits 100 px under the page top.
fn scroll_to_earlier(rig: &mut Rig<'_>) {
    let page = rig.bounds("remote-work").expect("the page");
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll_handle());
    let button = rig.bounds("work-earlier-rows").expect("Show earlier");
    let y = scroll.offset().y + (page.top() + px(100.0) - button.top());
    scroll.set_offset(gpui::point(px(0.0), y.min(px(0.0))));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
}

#[gpui::test]
fn showing_earlier_rows_keeps_the_row_on_screen_where_it_was(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1080);
    scroll_to_earlier(&mut rig);
    let before = top_row(&mut rig, 1071..=1100);
    rig.click("work-earlier-rows");
    rig.draw();
    assert!(rig.has("work-row-971"), "the rows above were added");
    // The row that was on top is where it was; the added rows fill
    // the button's place above it.
    let id: &'static str = Box::leak(format!("work-row-{}", before.0).into_boxed_str());
    assert_eq!(rig.bounds(id).map(|b| b.top()), Some(before.1));
    assert!(top_row(&mut rig, 971..=1100).0 < before.0);
}

#[gpui::test]
fn the_first_frame_after_showing_earlier_rows_is_already_in_place(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1080);
    scroll_to_earlier(&mut rig);
    let before = top_row(&mut rig, 1071..=1100);
    let button = rig.bounds("work-earlier-rows").expect("Show earlier");
    rig.cx
        .simulate_click(button.center(), gpui::Modifiers::none());
    rig.draw();
    // No frame had to move the rows back: the first one drawn after the
    // click already had them in place.
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.rows_corrected()), 0.0);
    let id: &'static str = Box::leak(format!("work-row-{}", before.0).into_boxed_str());
    assert_eq!(rig.bounds(id).map(|b| b.top()), Some(before.1));
}

#[gpui::test]
fn a_wheel_scroll_right_after_showing_earlier_rows_is_kept(cx: &mut TestAppContext) {
    let mut rig = runner_at(cx, 1080);
    scroll_to_earlier(&mut rig);
    let before = top_row(&mut rig, 1071..=1100);
    rig.view.update(rig.cx, RemoteWorkView::show_earlier);
    // Scrolled 200 px down before the next frame.
    let scroll = rig.view.read_with(rig.cx, |v, _| v.scroll_handle());
    let o = scroll.offset();
    scroll.set_offset(gpui::point(o.x, o.y - px(200.0)));
    rig.view.update(rig.cx, |_, cx| cx.notify());
    rig.draw();
    assert!(rig.has("work-row-971"), "the rows above were added");
    assert_eq!(rig.view.read_with(rig.cx, |v, _| v.rows_corrected()), 0.0);
    let id: &'static str = Box::leak(format!("work-row-{}", before.0).into_boxed_str());
    assert_eq!(rig.bounds(id).map(|b| b.top()), Some(before.1 - px(200.0)));
}

#[gpui::test]
fn the_last_earlier_rows_hand_focus_to_the_first_row_in_view(cx: &mut TestAppContext) {
    // From 141: one click shows 41.., the next reaches episode 1.
    let mut rig = runner_at(cx, 150);
    scroll_to_earlier(&mut rig);
    rig.click("work-earlier-rows");
    rig.draw();
    let (focus, _) = rig.view.read_with(rig.cx, |v, _| v.row_focus());
    assert!(!rig.cx.update(|window, _| focus.is_focused(window)));
    scroll_to_earlier(&mut rig);
    let (number, y) = top_row(&mut rig, 41..=200);
    rig.click("work-earlier-rows");
    rig.draw();
    assert!(!rig.has("work-earlier-rows"), "nothing is left above");
    // The row that was first in view holds focus, where it was: the
    // view did not move to episode 1.
    let (focus, at) = rig.view.read_with(rig.cx, |v, _| v.row_focus());
    assert_eq!(at, Some(number as usize - 1), "episode {number}");
    let (focused, drawn) = rig
        .cx
        .update(|window, _| (focus.is_focused(window), focus.is_rendered(window)));
    assert!(focused && drawn, "focused {focused}, drawn {drawn}");
    let id: &'static str = Box::leak(format!("work-row-{number}").into_boxed_str());
    let row = rig.bounds(id).expect("the focused row");
    let page = rig.bounds("remote-work").expect("the page");
    assert_eq!(row.top(), y, "the view stayed");
    assert!(
        row.top() >= page.top() && row.bottom() <= page.bottom(),
        "{row:?} in {page:?}"
    );
}

/// A catalogue over `fake` keeping its answers in `dir`, its clock at
/// `clock`, signed in as the tests' account.
fn kept_catalog(
    fake: &Arc<CatalogFake>,
    dir: &std::path::Path,
    runner: Runner,
    clock: &Arc<Mutex<std::time::SystemTime>>,
) -> Arc<Catalog> {
    let shared = SharedSession::default();
    shared.set(Some(session(None)));
    let disk = crate::services::catalog_cache::DiskCache::new(
        storage::CatalogCache::open(dir, storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
    );
    let clock = Arc::clone(clock);
    Arc::new(
        Catalog::new(fake.clone(), shared, runner, Arc::new(|| {}))
            .keeping_in(disk)
            .with_clock(Arc::new(move || *clock.lock().unwrap()))
            .with_pace(std::time::Duration::ZERO),
    )
}

fn at(secs: u64) -> Arc<Mutex<std::time::SystemTime>> {
    Arc::new(Mutex::new(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs),
    ))
}

/// The lists of the tests' account, with work 1 in them.
fn lists_with_one() -> crate::services::model::RemoteSnapshot {
    crate::services::model::RemoteSnapshot {
        entries: vec![tracker::fake::entry(
            MediaKind::Anime,
            1,
            "Kite Season",
            ListStatus::Current,
            3,
        )],
        owner: Some(session(None).viewer.id),
        ..Default::default()
    }
}

/// What the last run read, kept on disk.
fn last_run(
    fake: &Arc<CatalogFake>,
    dir: &std::path::Path,
    clock: &Arc<Mutex<std::time::SystemTime>>,
) {
    let c = kept_catalog(fake, dir, inline_runner(), clock);
    let k = key(MediaKind::Anime, 1);
    let page = tracker::PageRequest::first(crate::ui::work_details::CREDITS_PER_PAGE);
    c.details_tagged(k).0.unwrap();
    c.facts_tagged(k).0.unwrap();
    c.characters_tagged(k, page).0.unwrap();
    c.staff_tagged(k, page).0.unwrap();
}

#[gpui::test]
fn a_page_kept_from_the_last_run_draws_on_the_first_frame(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    last_run(&fake, dir.path(), &clock);
    let calls = fake.calls().len();

    let (jobs, runner) = held();
    let c = kept_catalog(&fake, dir.path(), runner, &clock);
    let mut rig = rig_over(
        cx,
        Arc::clone(&c),
        Some(lists_with_one()),
        (1600.0, 3200.0),
        key(MediaKind::Anime, 1),
    );
    // Nothing has run, yet the page and its sections are drawn.
    assert!(matches!(
        rig.view.read_with(rig.cx, |v, _| v.state().clone()),
        PageState::Ready(_)
    ));
    assert!(rig.has("work-related") && rig.has("work-character-0") && rig.has("work-staff-0"));
    // The user's entry comes from the synced lists, not the disk.
    assert!(rig.has("remote-work-status"));
    // Fresh: only the page's own read and the lists' check of kept
    // pages are asked, and neither asks the tracker anything.
    assert_eq!(run_held(&jobs, &mut rig), 2);
    assert_eq!(run_held(&jobs, &mut rig), 0);
    assert_eq!(c.requests().total(), 0, "{:?}", c.requests().all());
    assert_eq!(fake.calls().len(), calls);
    assert!(rig.has("remote-work-status"));
}

#[gpui::test]
fn a_stale_kept_page_is_drawn_then_replaced_by_the_new_one(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    last_run(&fake, dir.path(), &clock);
    *clock.lock().unwrap() += std::time::Duration::from_hours(2);
    fake.edit_work(1, |d| d.synopsis = Some("A new synopsis.".into()));

    let (jobs, runner) = held();
    let c = kept_catalog(&fake, dir.path(), runner, &clock);
    let mut rig = rig_over(cx, c, None, (1600.0, 3200.0), key(MediaKind::Anime, 1));
    let synopsis = |rig: &mut Rig<'_>| {
        rig.view.read_with(rig.cx, |v, _| match v.state() {
            PageState::Ready(d) => d.synopsis.clone(),
            _ => None,
        })
    };
    assert_eq!(
        synopsis(&mut rig).as_deref(),
        Some("The story of Kite Season.")
    );
    run_held(&jobs, &mut rig);
    assert_eq!(synopsis(&mut rig).as_deref(), Some("A new synopsis."));
}

#[gpui::test]
fn the_page_is_read_again_when_its_next_episode_airs(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    let c = kept_catalog(&fake, dir.path(), inline_runner(), &clock);
    let mut rig = rig_over(cx, c, None, (1600.0, 3200.0), key(MediaKind::Anime, 1));
    assert_eq!(fake.count("details"), 1);
    // Episode 9 airs two days and five hours on; a minute later the page
    // is read again, and says what airs next.
    let wait = std::time::Duration::from_mins(2 * 24 * 60 + 5 * 60 + 1);
    fake.edit_work(1, |d| {
        d.card.next_airing = Some(NextAiring {
            episode: 10,
            airing_at: NOW + 9 * 86_400 + 5 * 3600,
        });
    });
    *clock.lock().unwrap() += wait;
    rig.cx.executor().advance_clock(wait);
    rig.draw();
    assert_eq!(fake.count("details"), 2);
    let next = rig.view.read_with(rig.cx, |v, _| match v.state() {
        PageState::Ready(d) => d.card.next_airing.map(|n| n.episode),
        _ => None,
    });
    assert_eq!(next, Some(10));
}

#[gpui::test]
fn the_lists_of_another_account_never_mark_a_kept_page(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    last_run(&fake, dir.path(), &clock);
    let (jobs, runner) = held();
    let c = kept_catalog(&fake, dir.path(), runner, &clock);
    let mut theirs = lists_with_one();
    theirs.owner = Some(tracker::UserId(4242));
    let mut rig = rig_over(
        cx,
        c,
        Some(theirs),
        (1600.0, 3200.0),
        key(MediaKind::Anime, 1),
    );
    assert!(matches!(
        rig.view.read_with(rig.cx, |v, _| v.state().clone()),
        PageState::Ready(_)
    ));
    assert!(!rig.has("remote-work-status"), "not this account's lists");
    run_held(&jobs, &mut rig);
    assert!(!rig.has("remote-work-status"));
}

#[gpui::test]
fn a_stale_page_read_again_unchanged_draws_nothing_new(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    // The page as kept and as read again are the same: no entry on it.
    fake.edit_work(1, |d| d.list_entry = None);
    last_run(&fake, dir.path(), &clock);
    *clock.lock().unwrap() += std::time::Duration::from_hours(8 * 24);
    let (jobs, runner) = held();
    let c = kept_catalog(&fake, dir.path(), runner, &clock);
    let mut rig = rig_over(cx, c, None, (1600.0, 3200.0), key(MediaKind::Anime, 1));
    let notified = Arc::new(Mutex::new(0usize));
    let n = Arc::clone(&notified);
    let view = rig.view.clone();
    let _watch = rig
        .cx
        .update(|_, cx| cx.observe(&view, move |_, _| *n.lock().unwrap() += 1));
    let calls = fake.calls().len();
    while run_held(&jobs, &mut rig) > 0 {}
    assert_eq!(fake.count("characters"), 2, "{:?}", fake.calls());
    assert!(fake.calls().len() > calls, "read again");
    assert_eq!(*notified.lock().unwrap(), 0, "the same: no redraw");
    // The first page of credits, read again, replaces the kept one.
    assert_eq!(
        rig.sections().characters.items.len(),
        usize::from(crate::ui::work_details::CREDITS_PER_PAGE)
    );
}

#[gpui::test]
fn a_failed_read_again_keeps_the_sections_drawn(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    last_run(&fake, dir.path(), &clock);
    *clock.lock().unwrap() += std::time::Duration::from_hours(8 * 24);
    let (jobs, runner) = held();
    let c = kept_catalog(&fake, dir.path(), runner, &clock);
    let mut rig = rig_over(
        cx,
        Arc::clone(&c),
        None,
        (1600.0, 3200.0),
        key(MediaKind::Anime, 1),
    );
    assert!(rig.has("work-character-0"));
    // Nothing on disk to fall back on, and the sections' reads fail
    // (they go before the page's).
    c.clear_cache().unwrap();
    for _ in 0..3 {
        fake.fail_next(Error::Transport("offline".into()));
    }
    while run_held(&jobs, &mut rig) > 0 {}
    assert_eq!(fake.count("characters"), 2, "read again, and failed");
    assert!(matches!(
        rig.view.read_with(rig.cx, |v, _| v.state().clone()),
        PageState::Ready(_)
    ));
    assert!(rig.has("work-character-0") && rig.has("work-staff-0"));
    assert!(!rig.has("work-failed-characters") && !rig.has("work-failed-facts"));
    assert_eq!(rig.sections().characters.state, Load::Ready(()));
}

#[gpui::test]
fn a_page_that_still_names_an_aired_episode_is_read_again_a_few_times(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    let c = kept_catalog(&fake, dir.path(), inline_runner(), &clock);
    let mut rig = rig_over(cx, c, None, (1600.0, 3200.0), key(MediaKind::Anime, 1));
    assert_eq!(fake.count("details"), 1);
    let airs = NOW + 2 * 86_400 + 5 * 3600;
    let mut now = NOW;
    let mut step = |rig: &mut Rig<'_>, by: u64| {
        now += by;
        *clock.lock().unwrap() = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now);
        rig.view.update(rig.cx, |v, _| v.set_now(now));
        rig.cx
            .executor()
            .advance_clock(std::time::Duration::from_secs(by));
        rig.draw();
    };
    // The tracker keeps naming episode 9 as next, long after it aired.
    step(&mut rig, airs + 60 - NOW);
    assert_eq!(fake.count("details"), 2, "a minute after it airs");
    // Then 5, 10, 20 and 40 minutes on (and a second, past the
    // catalogue's own recheck).
    for (i, wait) in [301, 601, 1201, 2401].into_iter().enumerate() {
        step(&mut rig, wait - 1);
        assert_eq!(fake.count("details"), 2 + i, "not yet");
        step(&mut rig, 1);
        assert_eq!(fake.count("details"), 3 + i, "retry {i}");
    }
    // And no more.
    step(&mut rig, 6 * 3600);
    assert_eq!(fake.count("details"), 6);
}

#[gpui::test]
fn a_section_kept_for_another_session_is_not_drawn_on_this_page(cx: &mut TestAppContext) {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let clock = at(NOW);
    // The account's episodes, kept by the last run.
    let k = key(MediaKind::Anime, 1);
    kept_catalog(&fake, dir.path(), inline_runner(), &clock)
        .episodes_tagged(k)
        .0
        .unwrap();
    // This run opens the page signed out.
    let shared = SharedSession::default();
    let disk = crate::services::catalog_cache::DiskCache::new(
        storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
    );
    let at_now = Arc::clone(&clock);
    let (jobs, runner) = held();
    let c = Arc::new(
        Catalog::new(fake.clone(), shared.clone(), runner, Arc::new(|| {}))
            .keeping_in(disk)
            .with_clock(Arc::new(move || *at_now.lock().unwrap())),
    );
    let mut rig = rig_over(cx, c, None, (1600.0, 3200.0), k);
    while run_held(&jobs, &mut rig) > 0 {}
    // The account signs in; before the page reads itself again, its
    // episodes are asked for.
    shared.set(Some(session(None)));
    rig.click("work-tab-episodes");
    assert!(
        !matches!(rig.sections().episodes, Load::Ready(_)),
        "the account's kept episodes are not this page's"
    );
}
