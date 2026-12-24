// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Find episodes" over fake feeds and a fake season chain, with
//! fictional releases; nothing touches the network.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

use domain::{library::Number, playback::EpisodeProgress, time::Timestamp};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use sources::fake::release;

use super::*;
use crate::{
    feeds::{
        FeedMedia,
        find::tests::{Feeds, PLAIN, link, titles},
    },
    i18n::I18n,
    prefs::Prefs,
    services::anime::tests::{anime_work, fake_chain},
    settings::SettingsStore,
};

const SEASON_1: RemoteId = RemoteId(1);
const SEASON_2: RemoteId = RemoteId(2);

/// The dialog over the window, as the root shows it.
struct Host {
    panel: Entity<FindEpisodes>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        crate::ui::with_focus_keys(div())
            .size_full()
            .relative()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(theme.layout.page_pad.0)
                    .child(self.panel.clone()),
            )
    }
}

struct Panel<'a> {
    view: Entity<FindEpisodes>,
    events: Rc<RefCell<Vec<FindEpisodesEvent>>>,
    cx: &'a mut VisualTestContext,
}

fn globals(cx: &mut TestAppContext, language: &str) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new(language));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
}

/// The request for "Example Anime" on entry `target`.
fn request(target: RemoteId) -> OpenFindEpisodes {
    let mut t = titles("Example Anime");
    if target == SEASON_2 {
        t.english = Some("Example Anime 2nd Season".into());
    }
    OpenFindEpisodes {
        title: "Example Anime".into(),
        titles: t,
        local: None,
        remote: Some(tracker::sync::WorkKey {
            kind: tracker::MediaKind::Anime,
            id: target,
        }),
        format: Some(MediaFormat::Tv),
        episodes: None,
        episode: None,
        unsure: None,
        auto: None,
        from: None,
    }
}

/// Season 1 (12 episodes, finished), then season 2 (12 planned, airing),
/// read through a counter.
fn chain_reader(reads: Arc<AtomicUsize>) -> ChainReader {
    Arc::new(move |_| {
        reads.fetch_add(1, Ordering::SeqCst);
        Some(fake_chain(&[(1, Some(12), true), (2, Some(12), false)]))
    })
}

fn backend(feeds: &Feeds, store: Option<Store>, reads: Arc<AtomicUsize>) -> EpisodesBackend {
    EpisodesBackend {
        feeds: feeds.service.clone(),
        store,
        tracker: Some(TrackerKey::new("fake").unwrap()),
        chain: Some(chain_reader(reads)),
        progress: Vec::new(),
    }
}

fn open_with(
    request: OpenFindEpisodes,
    backend: EpisodesBackend,
    width: f32,
    cx: &mut TestAppContext,
) -> Panel<'_> {
    let events: Rc<RefCell<Vec<FindEpisodesEvent>>> = Rc::default();
    let seen = events.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| FindEpisodes::new(request, backend, window, cx));
        cx.subscribe(&panel, move |_, _, e: &FindEpisodesEvent, _| {
            seen.borrow_mut().push(e.clone());
        })
        .detach();
        Host { panel }
    });
    cx.simulate_resize(size(px(width), px(900.0)));
    let view = host.read_with(cx, |h, _| h.panel.clone());
    let mut p = Panel { view, events, cx };
    p.settle();
    p
}

fn open<'a>(feeds: &Feeds, target: RemoteId, cx: &'a mut TestAppContext) -> Panel<'a> {
    globals(cx, "en");
    let reads = Arc::new(AtomicUsize::new(0));
    open_with(request(target), backend(feeds, None, reads), 1280.0, cx)
}

fn leak(selector: &str) -> &'static str {
    Box::leak(selector.to_owned().into_boxed_str())
}

impl Panel<'_> {
    /// Runs until the chain is read and every feed answered: the reads
    /// run on threads of their own.
    fn settle(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            self.cx.run_until_parked();
            let done = self.view.read_with(self.cx, |p, _| {
                p.chain_task.is_none() && p.holdings_task.is_none() && !p.results.running()
            });
            if done {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never settled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn drawn(&mut self, selector: &str) -> bool {
        self.cx.debug_bounds(leak(selector)).is_some()
    }

    fn click(&mut self, selector: &str) {
        let at = self
            .cx
            .debug_bounds(leak(selector))
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_click(at.center(), Modifiers::none());
        self.cx.run_until_parked();
    }

    fn groups(&mut self) -> Rc<Vec<EpisodeGroup>> {
        self.view.update(self.cx, |p, _| p.groups())
    }

    /// The group titles as drawn, in order.
    fn titles(&mut self) -> Vec<String> {
        let groups = self.groups();
        self.view.update(self.cx, |p, cx| {
            groups
                .iter()
                .map(|g| covers_text(&g.covers, &p.on, cx).to_string())
                .collect()
        })
    }

    fn events(&self) -> Vec<FindEpisodesEvent> {
        self.events.borrow().clone()
    }
}

fn anime_feed(feeds: &Feeds, releases: &[(&str, u8)]) -> crate::feeds::FeedId {
    let (id, fake) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    fake.put(releases.iter().map(|(t, n)| release("x", t, *n)));
    id
}

#[gpui::test]
fn no_anime_feed_leads_to_settings_feeds(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, manga) = feeds.add("Manga Feed", PLAIN);
    let mut p = open(&feeds, SEASON_1, cx);
    assert_eq!(manga.queries().len(), 0, "a manga feed is not searched");
    assert!(p.drawn("find-ep-no-feeds"));
    assert!(!p.drawn("find-ep-feeds") && !p.drawn("find-ep-body"));
    p.click("find-ep-add-feed");
    assert_eq!(p.events(), vec![FindEpisodesEvent::AddFeed]);
}

#[gpui::test]
fn releases_are_grouped_by_the_episodes_they_cover(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 04 (1080p HEVC 10bit)", 1),
            ("[Other Subs] Example Anime - 04 [720p]", 2),
            ("[Example Subs] Example Anime (01-12) [BD 1080p] [Batch]", 3),
            (
                "[Example Subs] Example Anime - 03 [1080p][Sub ES Latino]",
                4,
            ),
        ],
    );
    let mut p = open(&feeds, SEASON_1, cx);
    assert_eq!(p.titles(), ["Episodes 1–12", "Episode 3", "Episode 4"]);
    // Each group drawn with its release, facts and both actions.
    for gi in 0..3 {
        assert!(p.drawn(&format!("find-ep-group-{gi}")), "{gi}");
        assert!(p.drawn(&format!("find-ep-release-{gi}")));
        assert!(p.drawn(&format!("find-ep-download-{gi}")));
        assert!(p.drawn(&format!("find-ep-play-{gi}")));
        assert!(p.drawn(&format!("find-ep-have-{gi}")), "New");
    }
    assert!(p.drawn("find-ep-batch-0") && !p.drawn("find-ep-batch-1"));
    assert!(p.drawn("find-ep-tag-2-0"), "the chips");
    // Two releases of episode 4 behind one chip.
    assert!(p.drawn("find-ep-expand-2") && !p.drawn("find-ep-expand-1"));
    p.click("find-ep-expand-2");
    assert!(p.drawn("find-ep-item-2-0") && p.drawn("find-ep-item-2-1"));
    assert!(p.drawn("find-ep-play-2-1"));
    assert!(p.drawn("find-ep-feeds"), "the feed lines");
}

#[gpui::test]
fn play_and_download_hand_the_release_on_with_its_episode(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let feed = anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 04 [1080p]", 1),
            ("[Example Subs] Example Anime (01-12) [Batch]", 2),
        ],
    );
    let mut p = open(&feeds, SEASON_1, cx);
    p.click("find-ep-play-1");
    p.click("find-ep-download-0");
    let events = p.events();
    let [
        FindEpisodesEvent::Play(play),
        FindEpisodesEvent::Download(download),
    ] = events.as_slice()
    else {
        panic!("{events:?}");
    };
    assert_eq!(play.picked.feed, feed);
    assert_eq!(play.episode, EpisodeNumber::whole(4));
    assert!(play.reading.is_some());
    assert!(download.picked.release.item.title.contains("01-12"));
    assert_eq!(download.episode, None, "a batch holds no one episode");
}

#[gpui::test]
fn the_episode_field_narrows_the_list_without_searching_again(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 04 [1080p]", 1),
            ("[Example Subs] Example Anime - 05 [1080p]", 2),
            ("[Example Subs] Example Anime (01-12) [Batch]", 3),
        ],
    );
    let mut p = open(&feeds, SEASON_1, cx);
    assert_eq!(p.groups().len(), 3);
    let field = p.view.read_with(p.cx, |v, _| v.episode_field().clone());
    field.update(p.cx, |f, cx| {
        f.insert("5", cx);
        cx.emit(FieldEvent::Changed);
    });
    p.cx.run_until_parked();
    assert_eq!(p.titles(), ["Episodes 1–12", "Episode 5"]);
    assert_eq!(p.view.read_with(p.cx, |v, _| v.searches()), 1);
    // Play on the batch asks for the episode typed.
    p.click("find-ep-play-0");
    let Some(FindEpisodesEvent::Play(pick)) = p.events().pop() else {
        panic!("no play");
    };
    assert_eq!(pick.episode, EpisodeNumber::whole(5));
    // Not a number: everything again.
    field.update(p.cx, |f, cx| {
        f.clear(cx);
        f.insert("x", cx);
        cx.emit(FieldEvent::Changed);
    });
    p.cx.run_until_parked();
    assert_eq!(p.groups().len(), 3);
}

#[gpui::test]
fn an_episode_asked_for_fills_the_field_and_says_why(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 07 [1080p]", 1),
            ("[Example Subs] Example Anime - 08 [1080p]", 2),
        ],
    );
    let mut r = request(SEASON_1);
    r.episode = EpisodeNumber::whole(7);
    r.unsure = Some(NeedsChoice::NotExact);
    let reads = Arc::new(AtomicUsize::new(0));
    let mut p = open_with(r, backend(&feeds, None, reads), 1280.0, cx);
    assert!(p.drawn("find-ep-unsure"));
    assert!(p.drawn("find-ep-why-not-exact"));
    let typed = p
        .view
        .read_with(p.cx, |v, cx| v.episode_field().read(cx).text().to_owned());
    assert_eq!(typed, "7");
    assert_eq!(p.titles(), ["Episode 7"]);
}

#[gpui::test]
fn the_chain_is_read_once_before_the_search(cx: &mut TestAppContext) {
    // An absolute number past season 1's 12 lands on the second season.
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 15 [1080p]", 1)]);
    let reads = Arc::new(AtomicUsize::new(0));
    let mut p = open_with(
        request(SEASON_2),
        backend(&feeds, None, reads.clone()),
        1280.0,
        cx,
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(p.view.read_with(p.cx, |v, _| v.searches()), 1);
    assert_eq!(p.titles(), ["Episode 3"]);
    let seasons = p
        .view
        .read_with(p.cx, |v, _| v.episodes().chain.seasons.len());
    assert_eq!(seasons, 2);
}

#[gpui::test]
fn without_a_chain_releases_are_placed_on_the_entry(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 03 [1080p]", 1)]);
    let mut b = backend(&feeds, None, Arc::default());
    b.chain = None;
    let mut p = open_with(request(SEASON_1), b, 1280.0, cx);
    assert_eq!(p.view.read_with(p.cx, |v, _| v.searches()), 1);
    assert_eq!(p.titles(), ["Episode 3"]);
}

#[gpui::test]
fn an_ambiguous_release_offers_its_readings(cx: &mut TestAppContext) {
    // `- 03` on the second season's page: its own episode 3, or season
    // 1's.
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 03 [1080p]", 1)]);
    let mut p = open(&feeds, SEASON_2, cx);
    assert!(p.drawn("find-ep-readings-0"));
    assert!(p.drawn("find-ep-sure-0"), "the Ambiguous tag");
    assert!(
        !p.drawn("find-ep-group-title-0"),
        "the select shows the reading chosen in its place"
    );
    // The tags sit under the select, not beside it.
    let select = p.cx.debug_bounds("find-ep-readings-0").unwrap();
    let sure = p.cx.debug_bounds("find-ep-sure-0").unwrap();
    assert!(sure.top() >= select.bottom(), "{select:?} {sure:?}");
    let before = p.groups()[0].covers.clone();
    let shown = |p: &mut Panel<'_>| {
        p.view.update(p.cx, |v, cx| {
            let s = v.selects[&0].read(cx);
            s.options()[s.selected().unwrap()].to_string()
        })
    };
    let first = shown(&mut p);
    p.click("find-ep-reading-0");
    p.click("find-ep-reading-0-option-1");
    let after = p.groups()[0].covers.clone();
    assert_ne!(shown(&mut p), first, "the select shows the new reading");
    assert_ne!(before, after);
    assert_eq!(p.view.read_with(p.cx, |v, _| v.results().reading(0)), 1);
    // Play follows the reading chosen.
    p.click("find-ep-play-0");
    let Some(FindEpisodesEvent::Play(pick)) = p.events().pop() else {
        panic!("no play");
    };
    assert_eq!(pick.reading.map(Covers::Placed), Some(after));
}

#[gpui::test]
fn what_the_user_has_tags_each_group(cx: &mut TestAppContext) {
    globals(cx, "en");
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("db.sqlite3")).unwrap();
    let work = anime_work(&store, &dir.path().join("library"), &[(None, 3), (None, 4)]);
    link(&store, work, "1");
    let four = store
        .chapters(work)
        .unwrap()
        .into_iter()
        .find(|c| c.number == Number::whole(4))
        .unwrap()
        .id;
    let position = domain::episode::PlaybackPosition::from_millis(760_000, 1_440_000).unwrap();
    store
        .record_playback(
            four,
            EpisodeProgress {
                position: Some(position),
                played_ms: None,
                watched: None,
                updated_at: Timestamp::from_millis(5),
            },
            None,
        )
        .unwrap();
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 03 [1080p]", 1),
            ("[Example Subs] Example Anime - 04 [1080p]", 2),
            ("[Example Subs] Example Anime - 05 [1080p]", 3),
            ("[Example Subs] Example Anime (01-12) [Batch]", 4),
        ],
    );
    let mut b = backend(&feeds, Some(store), Arc::default());
    b.progress = vec![(SEASON_1, 1)];
    let mut p = open_with(request(SEASON_1), b, 1280.0, cx);
    let tags: Vec<CoverageTag> = p.groups().iter().map(|g| g.tag).collect();
    assert_eq!(
        tags,
        [
            CoverageTag::OnDiskOf { have: 3, total: 12 },
            CoverageTag::OnDisk,
            CoverageTag::Watching(position),
            CoverageTag::New,
        ]
    );
    let text = p.view.update(p.cx, |_, cx| {
        coverage_badge(CoverageTag::Watching(position), cx).map(|(t, _)| t.to_string())
    });
    assert_eq!(text.as_deref(), Some("Watching · 12:40"));
    assert!(p.drawn("find-ep-have-2"));
}

#[gpui::test]
fn weak_matches_wait_behind_their_chip(cx: &mut TestAppContext) {
    // A sequel's episode on the first season's page is a weak match.
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 03 [1080p]", 1),
            ("[Example Subs] Example Anime S2 - 03 [1080p]", 2),
        ],
    );
    let mut p = open(&feeds, SEASON_1, cx);
    assert_eq!(p.groups().len(), 1);
    assert!(p.drawn("find-ep-weak"));
    p.click("find-ep-weak");
    assert_eq!(p.groups().len(), 2);
}

#[gpui::test]
fn at_360_px_the_dialog_fits_and_the_buttons_go_under(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 04 [1080p]", 1)]);
    let p = open_with(
        request(SEASON_1),
        backend(&feeds, None, Arc::default()),
        360.0,
        cx,
    );
    let dialog = p.cx.debug_bounds("find-episodes").unwrap();
    assert!(
        dialog.left() >= px(0.0) && dialog.right() <= px(360.0),
        "{dialog:?}"
    );
    let release = p.cx.debug_bounds("find-ep-release-0").unwrap();
    let play = p.cx.debug_bounds("find-ep-play-0").unwrap();
    assert!(play.top() > release.bottom(), "under the text");
    assert!(play.right() <= dialog.right());
}

#[gpui::test]
fn at_2560_px_the_dialog_keeps_its_width_centred(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 04 [1080p]", 1)]);
    let p = open_with(
        request(SEASON_1),
        backend(&feeds, None, Arc::default()),
        2560.0,
        cx,
    );
    let dialog = p.cx.debug_bounds("find-episodes").unwrap();
    assert!((dialog.size.width - px(PANEL_MAX)).abs() < px(1.0));
    let margins = (dialog.left(), px(2560.0) - dialog.right());
    assert!((margins.0 - margins.1).abs() <= px(1.0), "{margins:?}");
    let release = p.cx.debug_bounds("find-ep-release-0").unwrap();
    let play = p.cx.debug_bounds("find-ep-play-0").unwrap();
    assert!(play.left() > release.right(), "beside the text");
}

#[gpui::test]
fn escape_and_the_close_button_close_it(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 04 [1080p]", 1)]);
    let mut p = open(&feeds, SEASON_1, cx);
    p.click("find-ep-close");
    p.cx.simulate_keystrokes("escape");
    assert_eq!(
        p.events(),
        vec![FindEpisodesEvent::Close, FindEpisodesEvent::Close]
    );
}

#[gpui::test]
fn tags_and_coverage_read_as_the_design_writes_them(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    let p = open(&feeds, SEASON_1, cx);
    p.view.update(p.cx, |v, cx| {
        let es = Lang::with(parser::release::Language::Spanish, Variant::Latino);
        let jp = Lang::plain(parser::release::Language::Japanese);
        assert_eq!(tag_text(Tag::Resolution(Resolution::P1080), cx), "1080p");
        assert_eq!(tag_text(Tag::Codec(VideoCodec::H265), cx), "HEVC");
        assert_eq!(tag_text(Tag::BitDepth(BitDepth::Ten), cx), "10-bit");
        assert_eq!(tag_text(Tag::Source(Source::Bd), cx), "BD");
        assert_eq!(tag_text(Tag::Audio(jp), cx), "Audio JP");
        assert_eq!(tag_text(Tag::Audio(es), cx), "Dub ES Latino");
        assert_eq!(tag_text(Tag::Subtitles(es), cx), "Sub ES Latino");
        assert_eq!(tag_text(Tag::Language(es), cx), "ES Latino");
        assert_eq!(tag_text(Tag::Raw, cx), "Raw");
        let ep = |n| EpisodeNumber::whole(n).unwrap();
        let one = |n| EpisodeRange::single(ep(n));
        let extra = |kind, episodes| {
            Coverage::Extra(parser::episode_match::Extra {
                entry: SEASON_1,
                kind,
                episodes,
            })
        };
        assert_eq!(
            coverage_text(&extra(ExtraKind::Ova, Some(one(2))), &v.on, cx),
            "OVA 2"
        );
        assert_eq!(
            coverage_text(&extra(ExtraKind::Movie, None), &v.on, cx),
            "Film"
        );
        assert_eq!(
            coverage_text(
                &extra(ExtraKind::Special, EpisodeRange::new(ep(1), ep(3))),
                &v.on,
                cx
            ),
            "Special 1–3"
        );
        assert_eq!(
            coverage_text(&extra(ExtraKind::Prologue, Some(one(0))), &v.on, cx),
            "Episode 0"
        );
        assert_eq!(
            coverage_text(&Coverage::Episodes(Vec::new()), &v.on, cx),
            "No episode number"
        );
        let raw = Covers::Raw {
            season: Some(Season::new(3)),
            episodes: None,
        };
        assert_eq!(covers_text(&raw, &v.on, cx), "Season 3");
        let raw = Covers::Raw {
            season: None,
            episodes: None,
        };
        assert_eq!(covers_text(&raw, &v.on, cx), "No episode number");
        assert_eq!(confidence_badge(Confidence::Exact, cx), None);
        assert_eq!(confidence_badge(Confidence::NoMatch, cx), None);
        assert_eq!(
            confidence_badge(Confidence::Likely, cx).as_deref(),
            Some("Likely")
        );
        assert_eq!(
            confidence_badge(Confidence::Ambiguous, cx).as_deref(),
            Some("Ambiguous")
        );
    });
}

#[gpui::test]
fn the_dialog_speaks_spanish(cx: &mut TestAppContext) {
    globals(cx, "es");
    let feeds = Feeds::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let p = open_with(request(SEASON_1), backend(&feeds, None, reads), 1280.0, cx);
    p.view.update(p.cx, |v, cx| {
        assert_eq!(cx.t("find-ep-title"), "Buscar episodios");
        assert_eq!(cx.t("find-ep-no-feeds"), "No hay fuentes de anime");
        let es = Lang::with(parser::release::Language::Spanish, Variant::Castellano);
        assert_eq!(tag_text(Tag::Subtitles(es), cx), "Sub ES Castellano");
        let ep = EpisodeNumber::whole(4).unwrap();
        let span = |entry| Span {
            entry,
            season: Some(Season::new(2)),
            episodes: EpisodeRange::single(ep),
        };
        assert_eq!(
            coverage_text(&Coverage::Episodes(vec![span(SEASON_2)]), &v.on, cx),
            "Temporada 2 · Episodio 4"
        );
        assert_eq!(
            coverage_text(&Coverage::Episodes(vec![span(SEASON_1)]), &v.on, cx),
            "Episodio 4",
            "the page's own season goes unsaid"
        );
        assert_eq!(
            reading_text(&Coverage::Episodes(vec![span(SEASON_1)]), &v.on, true, cx),
            "Temporada 2 · Episodio 4"
        );
    });
}

#[test]
fn an_episode_is_typed_as_a_number() {
    assert_eq!(parse_episode(" 7 "), EpisodeNumber::whole(7));
    assert_eq!(
        parse_episode("12.5").map(|e| e.number().thousandths()),
        Some(12_500)
    );
    assert_eq!(parse_episode(""), None);
    assert_eq!(parse_episode("   "), None);
    assert_eq!(parse_episode("seven"), None);
}

#[test]
fn a_position_reads_as_a_clock() {
    assert_eq!(clock(Duration::from_secs(760)), "12:40");
    assert_eq!(clock(Duration::from_secs(5)), "0:05");
    assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    assert_eq!(clock(Duration::from_secs(3600)), "1:00:00");
}

#[test]
fn a_page_with_no_entry_is_matched_alone() {
    let mut r = request(SEASON_1);
    r.remote = None;
    let on = entry_of(&r, None);
    assert_eq!(on.target.id, RemoteId(0));
    let chain = fake_chain(&[(1, Some(12), true)]);
    let on = entry_of(&request(SEASON_1), Some(&chain));
    assert_eq!(on.target.id, SEASON_1);
    assert_eq!(on.chain.seasons.len(), 1);
}

#[test]
fn a_reading_of_one_episode_names_it() {
    let ep = EpisodeNumber::whole(4).unwrap();
    let span = |entry, episodes| Span {
        entry,
        season: None,
        episodes,
    };
    let one = Coverage::Episodes(vec![span(SEASON_1, EpisodeRange::single(ep))]);
    assert_eq!(single(&one, SEASON_1), Some(ep));
    assert_eq!(single(&one, SEASON_2), None, "another entry's");
    let many = Coverage::Episodes(vec![span(
        SEASON_1,
        EpisodeRange::new(ep, EpisodeNumber::whole(5).unwrap()).unwrap(),
    )]);
    assert_eq!(single(&many, SEASON_1), None);
    let two = Coverage::Episodes(vec![
        span(SEASON_1, EpisodeRange::single(ep)),
        span(SEASON_2, EpisodeRange::single(ep)),
    ]);
    assert_eq!(single(&two, SEASON_1), None);
}

/// One-click Play for episode 4, English subtitles wanted.
fn auto_request() -> OpenFindEpisodes {
    let mut r = request(SEASON_1);
    r.episode = EpisodeNumber::whole(4);
    r.auto = Some(crate::feeds::find::anime::play::PlayPrefs::default());
    r
}

#[gpui::test]
fn one_click_play_plays_the_pick_without_showing_the_list(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    let feed = anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime - 04 [720p][Sub EN]", 40),
            ("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30),
            ("[Example Subs] Example Anime - 05 [1080p][Sub EN]", 50),
        ],
    );
    let reads = Arc::new(AtomicUsize::new(0));
    let p = open_with(auto_request(), backend(&feeds, None, reads), 1280.0, cx);
    let events = p.events();
    let [FindEpisodesEvent::Play(pick)] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert!(pick.auto, "picked on its own");
    assert_eq!(pick.picked.feed, feed);
    assert!(
        pick.picked.release.item.title.contains("1080p"),
        "the quality preferred"
    );
    assert_eq!(pick.episode, EpisodeNumber::whole(4));
    assert!(!p.view.read_with(p.cx, |v, _| v.picking()));
    assert!(p.view.read_with(p.cx, |v, _| v.request().unsure.is_none()));
}

#[gpui::test]
fn one_click_play_with_nothing_sure_shows_the_list_unsure(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    // Too few seeders.
    anime_feed(
        &feeds,
        &[("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 2)],
    );
    let reads = Arc::new(AtomicUsize::new(0));
    let mut p = open_with(auto_request(), backend(&feeds, None, reads), 1280.0, cx);
    assert_eq!(p.events(), vec![FindEpisodesEvent::Choose]);
    assert!(!p.view.read_with(p.cx, |v, _| v.picking()));
    assert_eq!(
        p.view.read_with(p.cx, |v, _| v.request().unsure),
        Some(NeedsChoice::FewSeeders)
    );
    p.cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(p.drawn("find-ep-unsure"));
    assert!(p.drawn("find-ep-why-few-seeders"), "says why");
    assert!(!p.drawn("find-ep-why-no-language"));
    // Searching again does not pick again.
    p.view.update(p.cx, FindEpisodes::search);
    p.settle();
    assert_eq!(p.events(), vec![FindEpisodesEvent::Choose]);
}

#[gpui::test]
fn one_click_play_waits_for_every_feed(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[("[Example Subs] Example Anime - 04 [1080p][Sub EN]", 30)],
    );
    let reads = Arc::new(AtomicUsize::new(0));
    let p = open_with(auto_request(), backend(&feeds, None, reads), 1280.0, cx);
    // Picking never happens while a feed is still out.
    let running = AnimeResults::default();
    assert!(running.running());
    let mut r = p.view.read_with(p.cx, |v, _| v.request().clone());
    assert_eq!(r.auto, None, "taken once the search ended");
    r.auto = Some(crate::feeds::find::anime::play::PlayPrefs::default());
    p.view.update(p.cx, |v, cx| {
        v.request = r;
        v.results = running;
        v.settle_auto(cx);
        assert!(v.picking());
    });
}

#[gpui::test]
fn one_click_play_says_no_release_is_in_the_subtitle_languages(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[("[Example Subs] Example Anime - 04 [1080p][Sub FR]", 40)],
    );
    let reads = Arc::new(AtomicUsize::new(0));
    let mut p = open_with(auto_request(), backend(&feeds, None, reads), 1280.0, cx);
    assert_eq!(p.events(), vec![FindEpisodesEvent::Choose]);
    p.cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(p.drawn("find-ep-why-no-language"));
    assert!(!p.drawn("find-ep-why-few-seeders"));
}

#[gpui::test]
fn every_reason_has_short_words_in_english_and_spanish(cx: &mut TestAppContext) {
    let reasons = [
        NeedsChoice::NoRelease,
        NeedsChoice::WeakTitle,
        NeedsChoice::NotExact,
        NeedsChoice::NotRegular,
        NeedsChoice::NotPlayable,
        NeedsChoice::FewSeeders,
        NeedsChoice::NoLanguage,
    ];
    for language in ["en", "es"] {
        globals(cx, language);
        let words: Vec<String> = cx.update(|cx| {
            reasons
                .iter()
                .map(|r| why_text(*r, cx).expect("a badge").to_string())
                .collect()
        });
        let unique: HashSet<&String> = words.iter().collect();
        assert_eq!(unique.len(), reasons.len(), "{language}: {words:?}");
        for w in &words {
            assert!(!w.starts_with("find-ep-"), "{language}: {w} is translated");
            assert!(w.chars().count() <= 48, "{language}: {w} is short");
        }
        let few = cx.update(|cx| why_text(NeedsChoice::FewSeeders, cx).unwrap());
        let expected = if language == "en" {
            "Fewer seeders than you set"
        } else {
            "Menos semillas de las que pusiste"
        };
        assert_eq!(few, expected);
    }
    assert!(
        cx.update(|cx| why_text(NeedsChoice::AlwaysChoose, cx))
            .is_none()
    );
}

/// Season 2's page with a batch of many tags, an episode read two ways
/// and an episode with two releases: every kind of row.
fn busy_feed(feeds: &Feeds) {
    anime_feed(
        feeds,
        &[
            (
                "[Example Subs] Example Anime 2nd Season (01-12) [BD 1080p HEVC 10bit Dual Audio] \
                 [Sub EN][Sub ES Latino][Sub PT BR][Batch] Complete Collection With Extras",
                30,
            ),
            ("[Example Subs] Example Anime - 03 [1080p][Sub EN]", 1),
            (
                "[Example Subs] Example Anime 2nd Season - 05 [720p][Sub EN]",
                5,
            ),
            (
                "[Other Subs] Example Anime 2nd Season - 05 [1080p WEB][Sub ES]",
                12,
            ),
        ],
    );
}

/// The selectors drawn under `prefix`, numbered from 0 until one is not.
fn numbered(p: &mut Panel<'_>, prefix: &str) -> Vec<gpui::Bounds<Pixels>> {
    (0..)
        .map_while(|i| p.cx.debug_bounds(leak(&format!("{prefix}-{i}"))))
        .collect()
}

fn inside(inner: gpui::Bounds<Pixels>, outer: gpui::Bounds<Pixels>) -> bool {
    let e = px(0.5);
    inner.left() >= outer.left() - e
        && inner.right() <= outer.right() + e
        && inner.top() >= outer.top() - e
        && inner.bottom() <= outer.bottom() + e
}

fn overlap(a: gpui::Bounds<Pixels>, b: gpui::Bounds<Pixels>) -> bool {
    let e = px(0.5);
    a.left() < b.right() - e
        && b.left() < a.right() - e
        && a.top() < b.bottom() - e
        && b.top() < a.bottom() - e
}

/// Card `card` of `width` lies in the dialog, its `parts` inside it
/// and apart, and its tags (`{tags}-N`) uncut. Whether it reads two
/// ways, its select named by `at`.
fn check_card(
    p: &mut Panel<'_>,
    width: f32,
    dialog: gpui::Bounds<Pixels>,
    card: &str,
    at: &str,
    tags: &str,
    parts: &[String],
) -> bool {
    let card_b =
        p.cx.debug_bounds(leak(card))
            .unwrap_or_else(|| panic!("{width}: {card} not drawn"));
    assert!(inside(card_b, dialog), "{width}: {card} out of the dialog");
    let drawn: Vec<(String, gpui::Bounds<Pixels>)> = parts
        .iter()
        .filter_map(|s| p.cx.debug_bounds(leak(s)).map(|b| (s.clone(), b)))
        .collect();
    for (s, b) in &drawn {
        assert!(
            inside(*b, card_b),
            "{width}: {s} {b:?} clipped by {card_b:?}"
        );
    }
    for (i, (a, ab)) in drawn.iter().enumerate() {
        for (b, bb) in &drawn[i + 1..] {
            assert!(
                !overlap(*ab, *bb),
                "{width}: {a} {ab:?} overlaps {b} {bb:?}"
            );
        }
    }
    let chips = numbered(p, tags);
    assert!(!chips.is_empty(), "{width}: {card} has its tags");
    for b in chips {
        assert!(inside(b, card_b), "{width}: a tag of {card} {b:?} is cut");
    }
    p.drawn(&format!("find-ep-readings-{at}"))
}

fn rows_fit(width: f32, cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    busy_feed(&feeds);
    let reads = Arc::new(AtomicUsize::new(0));
    let events: Rc<RefCell<Vec<FindEpisodesEvent>>> = Rc::default();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| {
            FindEpisodes::new(request(SEASON_2), backend(&feeds, None, reads), window, cx)
        });
        Host { panel }
    });
    cx.simulate_resize(size(px(width), px(2400.0)));
    let view = host.read_with(cx, |h, _| h.panel.clone());
    let mut p = Panel { view, events, cx };
    p.settle();
    // Open every group of more than one release.
    let groups = p.groups();
    for (gi, g) in groups.iter().enumerate() {
        if g.items.len() > 1 {
            p.click(&format!("find-ep-expand-{gi}"));
        }
    }
    let dialog = p.cx.debug_bounds("find-episodes").unwrap();
    assert!(
        dialog.left() >= px(0.0) && dialog.right() <= px(width),
        "{width}: {dialog:?}"
    );
    let mut ambiguous = false;
    let mut cards = 0;
    for (gi, g) in groups.iter().enumerate() {
        let parts = |title: &str, tags: &str, release: &str, facts: &str, actions: &str| {
            vec![
                title.to_owned(),
                tags.to_owned(),
                release.to_owned(),
                facts.to_owned(),
                actions.to_owned(),
            ]
        };
        let title = if p.drawn(&format!("find-ep-readings-{gi}")) {
            format!("find-ep-readings-{gi}")
        } else {
            format!("find-ep-group-title-{gi}")
        };
        ambiguous |= check_card(
            &mut p,
            width,
            dialog,
            &format!("find-ep-group-{gi}"),
            &gi.to_string(),
            &format!("find-ep-tag-{gi}"),
            &parts(
                &title,
                &format!("find-ep-tags-{gi}"),
                &format!("find-ep-release-{gi}"),
                &format!("find-ep-facts-{gi}"),
                &format!("find-ep-actions-{gi}"),
            ),
        );
        cards += 1;
        if g.items.len() > 1 {
            for ii in 0..g.items.len() {
                let at = format!("{gi}-{ii}");
                ambiguous |= check_card(
                    &mut p,
                    width,
                    dialog,
                    &format!("find-ep-item-{at}"),
                    &at,
                    &format!("find-ep-item-tag-{at}"),
                    &parts(
                        &format!("find-ep-readings-{at}"),
                        &format!("find-ep-item-tags-{at}"),
                        &format!("find-ep-item-release-{at}"),
                        &format!("find-ep-item-facts-{at}"),
                        &format!("find-ep-item-actions-{at}"),
                    ),
                );
                cards += 1;
            }
        }
    }
    assert!(cards >= 5, "{width}: every kind of row drawn ({cards})");
    assert!(ambiguous, "{width}: a row reads two ways");
    // The buttons beside the text when wide, under it when narrow, and
    // right-aligned either way.
    let release = p.cx.debug_bounds("find-ep-release-0").unwrap();
    let actions = p.cx.debug_bounds("find-ep-actions-0").unwrap();
    let card = p.cx.debug_bounds("find-ep-group-0").unwrap();
    if width < 600.0 {
        assert!(actions.top() >= release.bottom(), "{width}: under the text");
    } else {
        assert!(
            actions.left() >= release.right(),
            "{width}: beside the text"
        );
    }
    let play = p.cx.debug_bounds("find-ep-play-0").unwrap();
    assert!(
        card.right() - play.right() <= px(14.0),
        "{width}: Play ends the row"
    );
}

#[gpui::test]
fn rows_fit_at_360_px(cx: &mut TestAppContext) {
    rows_fit(360.0, cx);
}

#[gpui::test]
fn rows_fit_at_740_px(cx: &mut TestAppContext) {
    rows_fit(740.0, cx);
}

#[gpui::test]
fn rows_fit_at_2560_px(cx: &mut TestAppContext) {
    rows_fit(2560.0, cx);
}

#[gpui::test]
fn feeds_are_chips_on_one_line(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 04 [1080p]", 1)]);
    feeds.add_for("Quiet Feed", PLAIN, &[FeedMedia::Anime]);
    let reads = Arc::new(AtomicUsize::new(0));
    let mut p = open_with(request(SEASON_1), backend(&feeds, None, reads), 740.0, cx);
    let chips = numbered(&mut p, "find-feed");
    assert_eq!(chips.len(), 2);
    assert!(
        (chips[0].top() - chips[1].top()).abs() < px(1.0),
        "side by side: {chips:?}"
    );
    assert!(chips[1].left() >= chips[0].right());
    assert!(
        !p.drawn("find-feed-none-0") && p.drawn("find-feed-none-1"),
        "the empty one dimmed"
    );
}

#[gpui::test]
fn a_batch_names_its_season(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime (01-04) [1080p]", 1),
            ("[Example Subs] Example Anime - 05 [1080p]", 2),
        ],
    );
    let mut p = open(&feeds, SEASON_1, cx);
    let groups = p.groups();
    let shown: Vec<String> = p.view.update(p.cx, |v, cx| {
        groups
            .iter()
            .map(|g| group_text(g, &v.on, cx).to_string())
            .collect()
    });
    assert_eq!(shown, ["Season 1 · Episodes 1–4", "Episode 5"]);
}

#[gpui::test]
fn a_batch_without_seasons_names_none(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[("[Example Subs] Example Anime (01-04) [1080p]", 1)],
    );
    let mut b = backend(&feeds, None, Arc::default());
    b.chain = None;
    let mut p = open_with(request(SEASON_1), b, 1280.0, cx);
    let groups = p.groups();
    let shown = p
        .view
        .update(p.cx, |v, cx| group_text(&groups[0], &v.on, cx).to_string());
    assert_eq!(shown, "Episodes 1–4");
}

#[gpui::test]
fn seeders_are_coloured_by_health(cx: &mut TestAppContext) {
    assert_eq!(seeder_health(0), Health::Low);
    assert_eq!(seeder_health(1), Health::Low);
    assert_eq!(seeder_health(2), Health::Fair);
    assert_eq!(seeder_health(9), Health::Fair);
    assert_eq!(seeder_health(10), Health::Good);
    assert_eq!(seeder_health(u32::MAX), Health::Good);
    let theme = Theme::shelf_dark("sans-serif".into());
    assert_eq!(seeders_color(Health::Low, &theme), Some(theme.colors.error));
    assert_eq!(seeders_color(Health::Fair, &theme), None);
    assert_eq!(
        seeders_color(Health::Good, &theme),
        Some(theme.colors.success)
    );
    // The colour lands on the seeders and nothing else of the line.
    let feeds = Feeds::new();
    anime_feed(&feeds, &[("[Example Subs] Example Anime - 04 [1080p]", 12)]);
    let p = open(&feeds, SEASON_1, cx);
    p.view.update(p.cx, |v, cx| {
        let found = &v.results.found[0];
        let (text, range) = facts_parts(found, Some("Anime Feed"), SystemTime::now(), cx);
        assert_eq!(&text[range.unwrap()], "12 seeders");
        assert!(text.ends_with("Anime Feed"));
    });
}

#[gpui::test]
fn an_unnumbered_season_pack_shows_as_a_batch_of_the_season(cx: &mut TestAppContext) {
    globals(cx, "en");
    let feeds = Feeds::new();
    anime_feed(
        &feeds,
        &[
            ("[Example Subs] Example Anime (BD 1080p)", 41),
            ("[Example Subs] Example Anime - 05 [1080p]", 2),
        ],
    );
    let mut b = backend(&feeds, None, Arc::default());
    b.chain = Some(Arc::new(|_| Some(fake_chain(&[(1, Some(26), true)]))));
    let mut p = open_with(request(SEASON_1), b, 1280.0, cx);
    let groups = p.groups();
    let shown: Vec<String> = p.view.update(p.cx, |v, cx| {
        groups
            .iter()
            .map(|g| group_text(g, &v.on, cx).to_string())
            .collect()
    });
    assert_eq!(shown, ["Season 1 · Episodes 1–26", "Episode 5"]);
    assert!(p.drawn("find-ep-batch-0") && !p.drawn("find-ep-batch-1"));
    assert!(!p.drawn("find-ep-weak"), "no weak match left");
}

#[gpui::test]
fn a_feed_chip_counts_what_its_answer_left_out(cx: &mut TestAppContext) {
    let feeds = Feeds::new();
    let (_, fake) = feeds.add_for("Anime Feed", PLAIN, &[FeedMedia::Anime]);
    fake.put([
        release("x", "[Example Subs] Example Anime - 03 [1080p]", 1),
        release("x", "[Example Subs] Other Sample - 03 [1080p]", 2),
    ]);
    let mut dropped = sources::link::DropCounts::default();
    dropped.add(sources::link::DropReason::NoLink);
    dropped.add(sources::link::DropReason::NoLink);
    fake.set_dropped(dropped);
    let (_, clean) = feeds.add_for("Clean Feed", PLAIN, &[FeedMedia::Anime]);
    clean.put([release("x", "[Example Subs] Example Anime - 04 [1080p]", 3)]);
    let mut p = open(&feeds, SEASON_1, cx);
    assert!(p.drawn("find-feed-left-out-0"));
    assert!(!p.drawn("find-feed-left-out-1"), "nothing left out");
    let left = p
        .view
        .read_with(p.cx, |v, _| v.results().feeds.as_ref().unwrap()[0].left_out);
    assert_eq!(
        left,
        LeftOut {
            query: 1,
            links: 2,
            unreadable: 0,
            capped: false
        }
    );
    let (short, why) = p.cx.update(|_, cx| left_out_text(left, cx));
    assert_eq!(short.as_ref(), "3 filtered");
    assert_eq!(
        why.as_ref(),
        "1 without every query word · 2 dropped by the link rules"
    );
    let capped = LeftOut {
        unreadable: 1,
        capped: true,
        ..LeftOut::default()
    };
    let (short, why) = p.cx.update(|_, cx| left_out_text(capped, cx));
    assert_eq!(short.as_ref(), "1+ filtered");
    assert_eq!(
        why.as_ref(),
        "1 with no title or link · Item cap reached: the rest was not read"
    );
}

#[gpui::test]
fn what_a_feed_left_out_reads_in_spanish(cx: &mut TestAppContext) {
    globals(cx, "es");
    let left = LeftOut {
        query: 2,
        links: 1,
        unreadable: 0,
        capped: false,
    };
    let (short, why) = cx.update(|cx| left_out_text(left, cx));
    assert_eq!(short.as_ref(), "3 filtrados");
    assert_eq!(
        why.as_ref(),
        "2 sin todas las palabras de la búsqueda · 1 descartado por las reglas de enlaces"
    );
}
