// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Tests of Discover's filter bar, advanced panel and chips. Included into
// `discover.rs`'s test module, whose helpers they use.

use gpui::{Bounds, MouseButton, Pixels, point};
use tracker::{CountRange, Country, StudioId};

use crate::ui::discover::filters::{BarPlan, ChipAction, ChipLook, Knob, Slider, set_knob, value_at};
use crate::services::discover::{Presence, StudioPick};

fn click(cx: &mut VisualTestContext, selector: &str) {
    let b = cx
        .debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector}"));
    cx.simulate_click(b.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn drawn(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .is_some()
}

fn last_sent(f: &Fixture) -> tracker::DiscoverFilters {
    f.fake.browses().pop().expect("a list was read").filters
}

/// Many filters on at once: enough chips to wrap.
fn many_filters(v: &mut DiscoverView, cx: &mut Context<DiscoverView>) {
    v.update_filters(
        |f| {
            f.year = Some(2019);
            f.formats = vec![MediaFormat::Tv, MediaFormat::Movie];
            f.statuses = vec![ReleaseStatus::Finished];
            f.advanced.country = Some(Country::Japan);
            f.advanced.sources = vec![tracker::SourceMaterial::Manga];
            f.advanced.episodes = CountRange {
                min: Some(12),
                max: Some(26),
            };
            f.advanced.duration = CountRange {
                min: Some(20),
                max: None,
            };
            f.advanced.years = CountRange {
                min: Some(2000),
                max: Some(2020),
            };
        },
        cx,
    );
}

#[test]
fn a_knob_stays_on_its_track_and_its_end_leaves_the_range_open() {
    let mut f = Filters::default();
    set_knob(&mut f, Slider::Episodes, Knob::Lo, 12, 2027);
    set_knob(&mut f, Slider::Episodes, Knob::Hi, 26, 2027);
    assert_eq!(
        f.advanced.episodes,
        CountRange {
            min: Some(12),
            max: Some(26)
        }
    );
    // A knob never passes the other.
    set_knob(&mut f, Slider::Episodes, Knob::Lo, 40, 2027);
    assert_eq!(f.advanced.episodes.min, Some(26));
    // At the ends of the track, the range is open there.
    set_knob(&mut f, Slider::Episodes, Knob::Hi, 999, 2027);
    set_knob(&mut f, Slider::Episodes, Knob::Lo, 0, 2027);
    assert!(f.advanced.episodes.is_open());
    // The tag rank: 0 is any.
    set_knob(&mut f, Slider::TagRank, Knob::Lo, 70, 2027);
    assert_eq!(f.advanced.min_tag_rank, Some(70));
    set_knob(&mut f, Slider::TagRank, Knob::Lo, 0, 2027);
    assert_eq!(f.advanced.min_tag_rank, None);
    // Years run from the first offered to next year.
    assert_eq!(value_at(Slider::Years, 1.0, 2027), 2027);
    assert_eq!(value_at(Slider::Years, 0.0, 2027), u32::from(FIRST_YEAR));
    assert_eq!(value_at(Slider::Duration, 0.5, 2027), 86);
}

#[test]
fn the_bar_is_one_row_until_a_control_would_be_too_narrow() {
    let wide = BarPlan::new(px(1500.0), 5, px(44.0));
    assert!(wide.wide && wide.rows == 1);
    // The search is two units and the gap between them.
    assert!((wide.unit * 7.0 + px(44.0) + FILTER_GAP * 7.0 - px(1500.0)).abs() < px(0.01));
    let narrow = BarPlan::new(px(700.0), 5, px(44.0));
    // The search alone, then the five controls and the button in threes.
    assert_eq!((narrow.wide, narrow.rows), (false, 3));
    let manga = BarPlan::new(px(700.0), 4, px(44.0));
    assert_eq!(manga.rows, 3, "four controls and the button");
}

#[gpui::test]
fn the_sliders_button_opens_the_panel_and_its_badge_counts_its_filters(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    assert!(!drawn(cx, "discover-advanced"));
    assert!(!drawn(cx, "discover-filters-badge"));
    click(cx, "discover-more-filters");
    assert!(drawn(cx, "discover-advanced"));
    // Japan, then two sources.
    click(cx, "discover-country-0");
    click(cx, "discover-source-0");
    click(cx, "discover-source-1");
    settle_in(cx);
    view.read_with(cx, |v, _| {
        assert_eq!(v.advanced_count(), 2);
        assert_eq!(v.filters().advanced.country, Some(Country::Japan));
    });
    assert!(drawn(cx, "discover-filters-badge"));
    let sent = last_sent(&f);
    assert_eq!(sent.country, Some(Country::Japan));
    assert_eq!(sent.sources.len(), 2);
    // Any takes the country back.
    click(cx, "discover-country-any");
    view.read_with(cx, |v, _| assert_eq!(v.filters().advanced.country, None));
    // A press on a track moves the nearer knob there.
    click(cx, "discover-slider-episodes");
    view.read_with(cx, |v, _| {
        assert!(!v.filters().advanced.episodes.is_open());
        assert_eq!(v.advanced_count(), 2);
    });
    // The panel stays open across tabs; manga has its own counts.
    view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
    settle_in(cx);
    assert!(drawn(cx, "discover-slider-chapters"));
    assert!(drawn(cx, "discover-slider-volumes"));
    assert!(!drawn(cx, "discover-slider-episodes"));
    view.update(cx, |v, cx| v.set_tab(MediaKind::Anime, cx));
    settle_in(cx);
    // Reset advanced takes them all back, and nothing else.
    view.update(cx, |v, cx| v.update_filters(|f| f.year = Some(2019), cx));
    click(cx, "discover-reset-advanced");
    view.read_with(cx, |v, _| {
        assert_eq!(v.filters().advanced, crate::services::discover::Advanced::default());
        assert_eq!(v.filters().year, Some(2019));
    });
    assert!(!drawn(cx, "discover-filters-badge"));
    click(cx, "discover-more-filters");
    assert!(!drawn(cx, "discover-advanced"), "closed again");
}

#[gpui::test]
fn the_list_filter_is_off_while_signed_out(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-more-filters");
    click(cx, "discover-presence-only");
    view.read_with(cx, |v, _| assert_eq!(v.filters().advanced.presence, Presence::Any));
}

#[gpui::test]
fn chips_remove_their_filter_and_clear_all_takes_every_one(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    f.fake.set_genres(&[("Drama", false), ("Comedy", false)]);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    view.update(cx, |v, cx| {
        v.update_filters(
            |f| {
                f.cycle_genre("Drama");
                f.cycle_genre("Comedy");
                f.cycle_genre("Comedy");
                f.sort = DiscoverSort::Score;
            },
            cx,
        );
        many_filters(v, cx);
    });
    settle_in(cx);
    let chips = view.read_with(cx, DiscoverView::chips);
    let labels: Vec<_> = chips.iter().map(|c| c.label.to_string()).collect();
    assert_eq!(
        labels,
        [
            "Drama",
            "Comedy",
            "2019",
            "Format: TV, Movie",
            "Status: Finished",
            "Country: Japan",
            "Source: Manga",
            "Years 2000 – 2020",
            "Episodes 12 – 26",
            "Duration 20 – 170+ min",
        ]
    );
    assert_eq!(
        chips.iter().map(|c| c.look).take(3).collect::<Vec<_>>(),
        [ChipLook::In, ChipLook::Out, ChipLook::Plain]
    );
    // The caption says the same.
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(caption.contains("Drama, not Comedy"), "{caption}");
    assert!(caption.contains("from Japan"), "{caption}");
    assert!(caption.contains("12 – 26 episodes"), "{caption}");
    // Removing the excluded genre takes it from the list sent.
    assert!(drawn(cx, "discover-chip-1"));
    click(cx, "discover-chip-remove-1");
    settle_in(cx);
    view.read_with(cx, |v, _| assert_eq!(v.filters().genres_out.len(), 0));
    assert_eq!(last_sent(&f).genres_excluded.len(), 0);
    // The format chip takes every format.
    view.update(cx, |v, cx| v.remove_chip(&ChipAction::Formats, cx));
    view.read_with(cx, |v, _| assert_eq!(v.filters().formats.len(), 0));
    view.update(cx, |v, cx| v.remove_chip(&ChipAction::Range(Slider::Episodes), cx));
    view.read_with(cx, |v, _| assert!(v.filters().advanced.episodes.is_open()));
    // Clear all: every filter goes; the order stays.
    click(cx, "discover-clear-all");
    view.read_with(cx, |v, cx| {
        assert_eq!(
            v.filters(),
            Filters {
                sort: DiscoverSort::Score,
                ..Filters::default()
            }
        );
        assert_eq!(v.chips(cx).len(), 0);
    });
    assert!(!drawn(cx, "discover-chips"));
}

/// The header drawn is as tall as the grid was told it is, with the
/// panel open and chips on, at `w` wide.
fn header_matches_its_plan(view: &Entity<DiscoverView>, w: f32, side: Pixels, cx: &mut VisualTestContext) {
    let theme = cx.update(|_, cx| Theme::get(cx).clone());
    let cb = ContentBox::new(px(w) - side, px(w), &theme);
    let plan = cx.update(|window, cx| view.read(cx).header_plan(cb.width, window, cx));
    let planned = DiscoverView::header_height(&plan, &theme);
    let header = cx.debug_bounds("discover-header").unwrap();
    assert!(
        (header.size.height - planned).abs() < px(0.5),
        "{w}: {header:?} vs {planned:?}"
    );
    let caption = cx.debug_bounds("discover-caption").unwrap();
    assert!(caption.bottom() <= header.bottom() + px(0.5), "{caption:?} {header:?}");
    // The grid starts under it, when it is in view at all.
    if let Some(card) = cx.debug_bounds("discover-card-0") {
        assert!(card.top() >= header.bottom() - px(0.5), "{card:?} {header:?}");
    }
}

#[gpui::test]
fn the_header_is_as_tall_as_planned_with_the_panel_and_chips(cx: &mut TestAppContext) {
    for w in [1280.0, 1000.0, 880.0] {
        let f = fixture(None, cx);
        anime(&f, 1..=12);
        let (view, side, cx) = beside_sidebar(&f, w, 900.0, cx);
        header_matches_its_plan(&view, w, side, cx);
        view.update(cx, |v, cx| {
            v.toggle_panel(cx);
            many_filters(v, cx);
        });
        settle_in(cx);
        header_matches_its_plan(&view, w, side, cx);
        // Opened, the folded chips still add up.
        if drawn(cx, "discover-chips-fold") {
            click(cx, "discover-chips-fold");
            header_matches_its_plan(&view, w, side, cx);
        }
    }
}

#[gpui::test]
fn on_a_narrow_window_many_chips_fold_into_one(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=12);
    let (view, side, cx) = beside_sidebar(&f, 880.0, 600.0, cx);
    view.update(cx, many_filters);
    settle_in(cx);
    assert!(drawn(cx, "discover-chips-fold"));
    assert!(!drawn(cx, "discover-chip-0"));
    let count = view.read_with(cx, |v, cx| v.chips(cx).len());
    let fold = cx.debug_bounds("discover-chips-fold").unwrap();
    let chips = cx.debug_bounds("discover-chips").unwrap();
    assert!(chips.size.height < px(33.0), "one row: {chips:?}");
    assert!(fold.left() >= side - px(0.5));
    // Opened, every chip shows, then Fewer folds them again.
    click(cx, "discover-chips-fold");
    for ix in 0..count {
        assert!(drawn(cx, &format!("discover-chip-{ix}")), "{ix}");
    }
    let open = cx.debug_bounds("discover-chips").unwrap();
    assert!(open.size.height > px(33.0) * 2.0, "{open:?}");
    click(cx, "discover-chips-fold");
    assert!(!drawn(cx, "discover-chip-0"));
    // A wide window never folds them.
    let f = fixture(None, cx);
    anime(&f, 1..=12);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 900.0, cx);
    view.update(cx, many_filters);
    settle_in(cx);
    assert!(!drawn(cx, "discover-chips-fold"));
    assert!(drawn(cx, "discover-chip-0"));
}

#[gpui::test]
fn on_a_wide_window_the_panel_and_chips_sit_centred_in_the_box(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=40);
    let (view, side, cx) = beside_sidebar(&f, 2560.0, 1440.0, cx);
    view.update(cx, |v, cx| {
        v.toggle_panel(cx);
        many_filters(v, cx);
    });
    settle_in(cx);
    let theme = cx.update(|_, cx| Theme::get(cx).clone());
    let area = px(2560.0) - side;
    let cb = ContentBox::new(area, px(2560.0), &theme);
    let margin = (area - cb.width) / 2.0;
    let (lo, hi) = (side + margin, side + margin + cb.width);
    for s in [
        "discover-filters",
        "discover-more-filters",
        "discover-advanced",
        "discover-chips",
        "discover-clear-all",
        "discover-reset-advanced",
        "discover-slider-duration",
        "discover-presence",
    ] {
        let b = cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        assert!(
            b.left() >= lo - px(0.5) && b.right() <= hi + px(0.5),
            "{s}: {b:?} in {lo:?}..{hi:?}"
        );
    }
    for s in ["discover-filters", "discover-advanced"] {
        let b = cx.debug_bounds(s).unwrap();
        let (left, right) = (b.left() - side, px(2560.0) - b.right());
        assert!((left - right).abs() <= px(1.0), "{s}: {left:?} vs {right:?}");
    }
    // The button ends the bar, square, level with the search.
    let button = cx.debug_bounds("discover-more-filters").unwrap();
    let search = cx.debug_bounds("discover-search").unwrap();
    let bar = cx.debug_bounds("discover-filters").unwrap();
    assert!((button.right() - bar.right()).abs() < px(0.5));
    assert!((button.size.width - button.size.height).abs() < px(0.5));
    assert!((button.bottom() - search.bottom()).abs() < px(0.5));
    header_matches_its_plan(&view, 2560.0, side, cx);
}

#[gpui::test]
fn on_the_smallest_window_the_panel_and_chips_do_not_overflow(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=12);
    let (view, side, cx) = beside_sidebar(&f, 880.0, 600.0, cx);
    view.update(cx, |v, cx| {
        v.toggle_panel(cx);
        many_filters(v, cx);
    });
    settle_in(cx);
    // Below the window's bottom for now: opened from here.
    view.update(cx, DiscoverView::toggle_chips);
    cx.run_until_parked();
    let inside = |b: Bounds<Pixels>, what: &str| {
        assert!(
            b.left() >= side - px(0.5) && b.right() <= px(880.5),
            "{what}: {b:?}"
        );
    };
    let count = view.read_with(cx, |v, cx| v.chips(cx).len());
    let mut all: Vec<String> = [
        "discover-filters",
        "discover-more-filters",
        "discover-advanced",
        "discover-chips",
        "discover-clear-all",
        "discover-reset-advanced",
        "discover-presence",
        "discover-slider-years",
        "discover-slider-tag-rank",
        "discover-country-any",
        "discover-chips-fold",
    ]
    .map(String::from)
    .to_vec();
    all.extend((0..count).map(|ix| format!("discover-chip-{ix}")));
    all.extend((0..crate::services::discover::SOURCES.len()).map(|ix| format!("discover-source-{ix}")));
    // The button's label shows on a narrow bar.
    let button = cx.debug_bounds("discover-more-filters").unwrap();
    assert!(button.size.width > px(100.0), "{button:?}");
    // The header is taller than the window: it scrolls with the grid,
    // and every part is inside the width wherever it is drawn.
    let mut seen = HashSet::new();
    for _ in 0..6 {
        for s in &all {
            if let Some(b) = cx.debug_bounds(Box::leak(s.clone().into_boxed_str())) {
                inside(b, s);
                seen.insert(s.clone());
            }
        }
        scroll_by(&view, px(300.0), cx);
    }
    let missed: Vec<_> = all.iter().filter(|s| !seen.contains(*s)).collect();
    assert!(missed.is_empty(), "never drawn: {missed:?}");
    view.update(cx, |v, _| {
        v.grid
            .0
            .borrow()
            .base_handle
            .set_offset(gpui::point(px(0.0), px(0.0)));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    // Manga too.
    view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
    settle_in(cx);
    for s in ["discover-advanced", "discover-slider-volumes", "discover-presence"] {
        inside(cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}")), s);
    }
}

#[gpui::test]
fn the_format_and_status_menus_are_checklists_of_the_tab(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-format");
    // TV, then Movie: both stay picked, the menu stays open.
    click(cx, "discover-format-option-0-0");
    click(cx, "discover-format-option-0-2");
    click(cx, "discover-format");
    settle_in(cx);
    assert_eq!(last_sent(&f).formats, [MediaFormat::Tv, MediaFormat::Movie]);
    view.update(cx, |v, cx| v.set_tab(MediaKind::Manga, cx));
    settle_in(cx);
    click(cx, "discover-format");
    // Manga offers its own three: Manga, Light novel, One-shot.
    assert!(drawn(cx, "discover-format-option-0-2"));
    assert!(!drawn(cx, "discover-format-option-0-3"));
    click(cx, "discover-format-option-0-1");
    click(cx, "discover-format");
    click(cx, "discover-status");
    click(cx, "discover-status-option-0-0");
    click(cx, "discover-status-option-0-3");
    click(cx, "discover-status");
    settle_in(cx);
    let sent = last_sent(&f);
    assert_eq!(sent.formats, [MediaFormat::Novel]);
    assert_eq!(
        sent.statuses,
        [ReleaseStatus::Releasing, ReleaseStatus::Hiatus]
    );
    assert_eq!(sent.season, None);
    view.read_with(cx, |v, cx| {
        let caption = v.caption(cx).to_string();
        assert!(caption.contains("Light novel"), "{caption}");
    });
}

#[gpui::test]
fn the_names_menu_cycles_in_out_and_off(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    f.fake.set_genres(&[("Drama", false)]);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-names");
    click(cx, "discover-names-option-0-0");
    view.read_with(cx, |v, _| assert_eq!(v.filters().genres, ["Drama"]));
    click(cx, "discover-names-option-0-0");
    view.read_with(cx, |v, _| {
        assert_eq!(v.filters().genres.len(), 0);
        assert_eq!(v.filters().genres_out, ["Drama"]);
    });
    settle_in(cx);
    assert_eq!(last_sent(&f).genres_excluded, ["Drama"]);
    view.read_with(cx, |v, cx| {
        assert_eq!(
            v.controls.names.read(cx).label().map(|l| l.to_string()),
            Some("not Drama".to_owned())
        );
    });
    click(cx, "discover-names-option-0-0");
    view.read_with(cx, |v, _| assert_eq!(v.filters(), Filters::default()));
}

fn studio() -> StudioPick {
    StudioPick {
        id: StudioId(4),
        name: "Hillside Works".into(),
    }
}

#[gpui::test]
fn a_studio_link_opens_its_works_as_a_chip_with_every_other_filter(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=6);
    // Two pages; the second repeats a work.
    f.fake.put_studio(StudioId(4), vec![vec![2, 4], vec![4, 6]]);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    view.update(cx, |v, cx| {
        v.update_filters(|f| f.year = Some(2001), cx);
        v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
    });
    settle_in(cx);
    assert_eq!(f.fake.studio_reads(), [(StudioId(4), 1), (StudioId(4), 2)]);
    let sent = last_sent(&f);
    assert_eq!(sent.ids, Some(vec![RemoteId(2), RemoteId(4), RemoteId(6)]));
    assert_eq!(sent.year, None, "the link narrows by the studio alone");
    let mut shown = ids(&view, cx);
    shown.sort_unstable();
    assert_eq!(shown, [2, 4, 6], "the studio's works alone");
    let chips = view.read_with(cx, DiscoverView::chips);
    assert_eq!(chips[0].label.to_string(), "Studio: Hillside Works");
    assert_eq!(chips[0].look, ChipLook::Studio);
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(caption.starts_with("Works by Hillside Works"), "{caption}");
    assert!(!caption.contains("Loading"), "{caption}");
    // Other filters narrow the studio's works further.
    view.update(cx, |v, cx| v.update_filters(|f| f.formats = vec![MediaFormat::Tv], cx));
    settle_in(cx);
    let sent = last_sent(&f);
    assert_eq!(sent.formats, [MediaFormat::Tv]);
    assert_eq!(sent.ids.map(|v| v.len()), Some(3));
    // The works are kept for the session: not read again.
    assert_eq!(f.fake.studio_reads().len(), 2);
    // Its chip takes it away: Discover as before, the format kept.
    click(cx, "discover-chip-remove-0");
    settle_in(cx);
    view.read_with(cx, |v, _| assert_eq!(v.filters().studio, None));
    let sent = last_sent(&f);
    assert_eq!((sent.ids, sent.formats), (None, vec![MediaFormat::Tv]));
}

#[gpui::test]
fn a_large_studio_shows_its_works_while_the_rest_come_in(cx: &mut TestAppContext) {
    use crate::services::catalog::Job;
    let jobs: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
    let queue = jobs.clone();
    let f = fixture_on(
        None,
        Arc::new(move |job| queue.lock().unwrap().push(job)),
        cx,
    );
    let pages: Vec<Vec<u64>> = (0..6).map(|p| (p * 25 + 1..=p * 25 + 25).collect()).collect();
    for id in 1..=150 {
        f.fake
            .put_work(RemoteKind::Anime, id, &format!("Show {id}"), false);
    }
    f.fake.put_studio(StudioId(4), pages);
    let view = headless(&f, cx);
    view.update(cx, |v, cx| {
        v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
    });
    show(&view, cx);
    let run = |cx: &mut TestAppContext| {
        let next: Vec<Job> = std::mem::take(&mut *jobs.lock().unwrap());
        for job in next {
            job();
        }
        cx.run_until_parked();
    };
    settle(cx);
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(caption.contains("Loading the studio's works…"), "{caption}");
    // Four pages: enough to start the list.
    for _ in 0..4 {
        run(cx);
    }
    assert_eq!(f.fake.studio_reads().len(), 4);
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(caption.contains("Loading the studio's works…"), "{caption}");
    // The list was asked for with the hundred so far.
    run(cx);
    let first = f.fake.browses();
    assert_eq!(
        first.last().and_then(|b| b.filters.ids.as_ref()).map(Vec::len),
        Some(100)
    );
    let shown = ids(&view, cx);
    assert_ne!(shown.len(), 0);
    // The rest come in: the list keeps the cards it shows, in place, and
    // is not read again from the top.
    for _ in 0..4 {
        run(cx);
    }
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(!caption.contains("Loading"), "{caption}");
    assert_eq!(ids(&view, cx), shown);
    let narrowed: Vec<usize> = f
        .fake
        .browses()
        .iter()
        .filter_map(|b| b.filters.ids.as_ref().map(Vec::len))
        .collect();
    assert!(narrowed.iter().all(|n| *n == 100), "{narrowed:?}");
    // Read on to its end, it goes on with the fifty that came since.
    for _ in 0..20 {
        view.update(cx, DiscoverView::load_more);
        run(cx);
    }
    let last = f.fake.browses().pop().unwrap();
    assert_eq!(last.filters.ids.map(|v| v.len()), Some(50));
    let all = ids(&view, cx);
    assert_eq!(&all[..shown.len()], shown.as_slice(), "in place");
    let mut unique = all.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!((all.len(), unique.len()), (150, 150));
}

#[gpui::test]
fn a_studio_page_that_fails_offers_a_retry_in_the_caption(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    let pages: Vec<Vec<u64>> = (0..5).map(|p| (p * 25 + 1..=p * 25 + 25).collect()).collect();
    for id in 1..=125 {
        f.fake
            .put_work(RemoteKind::Anime, id, &format!("Show {id}"), false);
    }
    f.fake.put_studio(StudioId(4), pages);
    f.fake.fail_studio_page(5);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    view.update(cx, |v, cx| {
        v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
    });
    settle_in(cx);
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(caption.contains("Not all of the studio's works"), "{caption}");
    assert!(!caption.contains("Loading"), "{caption}");
    assert_ne!(ids(&view, cx).len(), 0, "the cards so far stay");
    click(cx, "discover-studio-retry");
    settle_in(cx);
    let caption = view.read_with(cx, |v, cx| v.caption(cx).to_string());
    assert!(!caption.contains("Not all") && !caption.contains("Loading"), "{caption}");
    assert!(!drawn(cx, "discover-studio-retry"));
    assert_eq!(f.fake.studio_reads().iter().filter(|(_, p)| *p == 5).count(), 2);
}

#[gpui::test]
fn a_rate_limited_studio_page_is_read_again_after_the_wait(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    f.fake.put_studio(StudioId(4), vec![vec![1], vec![2]]);
    f.fake.fail_studio_page_with(
        2,
        tracker::Error::RateLimited {
            retry_in: Some(Duration::from_secs(5)),
        },
    );
    let view = headless(&f, cx);
    view.update(cx, |v, cx| {
        v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
    });
    show(&view, cx);
    settle(cx);
    view.read_with(cx, |v, _| assert!(!v.studio_failed(), "it waits by itself"));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    settle(cx);
    assert_eq!(f.fake.studio_reads().iter().filter(|(_, p)| *p == 2).count(), 2);
    assert!(view.read_with(cx, |v, _| v.lists.studio(StudioId(4)).unwrap().complete()));
}

#[gpui::test]
fn changing_filters_does_not_restart_a_studios_collection(cx: &mut TestAppContext) {
    use crate::services::catalog::Job;
    let jobs: Arc<std::sync::Mutex<Vec<Job>>> = Arc::default();
    let queue = jobs.clone();
    let f = fixture_on(
        None,
        Arc::new(move |job| queue.lock().unwrap().push(job)),
        cx,
    );
    anime(&f, 1..=2);
    f.fake.put_studio(StudioId(4), vec![vec![1], vec![2]]);
    let view = headless(&f, cx);
    view.update(cx, |v, cx| {
        v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
    });
    show(&view, cx);
    settle(cx);
    // The first page is being read; the filters change meanwhile.
    for sort in [DiscoverSort::Score, DiscoverSort::Popularity] {
        view.update(cx, |v, cx| v.set_sort(sort, cx));
        settle(cx);
    }
    view.update(cx, |v, cx| v.update_filters(|f| f.formats = vec![MediaFormat::Tv], cx));
    settle(cx);
    let studio_jobs = |f: &Fixture| f.fake.studio_reads().len();
    let next: Vec<Job> = std::mem::take(&mut *jobs.lock().unwrap());
    for job in next {
        job();
    }
    cx.run_until_parked();
    assert_eq!(studio_jobs(&f), 1, "one read of the first page, not one per change");
}

#[gpui::test]
fn the_list_filter_neither_shows_nor_counts_once_signed_out(cx: &mut TestAppContext) {
    let f = fixture(Some(session(Some(true))), cx);
    anime(&f, 1..=2);
    let view = headless(&f, cx);
    show(&view, cx);
    view.update(cx, |v, cx| {
        v.update_filters(|f| f.advanced.presence = Presence::Only, cx);
    });
    settle(cx);
    let state = |view: &Entity<DiscoverView>, cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| {
            let chips: Vec<_> = v.chips(cx).into_iter().map(|c| c.label.to_string()).collect();
            (v.advanced_count(), chips, v.caption(cx).to_string())
        })
    };
    let (count, chips, caption) = state(&view, cx);
    assert_eq!((count, chips.as_slice()), (1, ["Only works in my lists".to_owned()].as_slice()));
    assert!(caption.contains("my lists"), "{caption}");
    assert_eq!(last_sent(&f).on_list, Some(true));
    f.shared.set(None);
    status_changed(&f, cx);
    settle(cx);
    let (count, chips, caption) = state(&view, cx);
    assert_eq!((count, chips.len()), (0, 0), "{chips:?}");
    assert!(!caption.contains("my lists"), "{caption}");
    assert_eq!(last_sent(&f).on_list, None);
    // Kept, should the account come back.
    view.read_with(cx, |v, _| assert_eq!(v.filters().advanced.presence, Presence::Only));
}

/// What the panel holds fits the height planned for it, and fills it:
/// the grid, then Reset alone in the foot, inside the padding.
fn panel_holds_its_content(w: f32, cx: &mut VisualTestContext) {
    let panel = cx.debug_bounds("discover-advanced").unwrap();
    let floor = panel.bottom() - px(20.0) + px(0.5);
    for s in ["discover-reset-advanced", "discover-presence"] {
        let b = cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
        assert!(b.size.height > px(0.0), "{s}");
        assert!(b.bottom() <= floor, "{w}: {s} {b:?} past {floor:?} in {panel:?}");
    }
    let reset = cx.debug_bounds("discover-reset-advanced").unwrap();
    assert!(reset.top() >= cx.debug_bounds("discover-presence").unwrap().bottom());
    // No room planned for a note that is gone: Reset ends the panel, one
    // border and the padding above its bottom.
    assert!(reset.bottom() >= floor - px(2.0), "{w}: {reset:?} short of {floor:?}");
    // At the right, where the note used to leave it.
    assert!(
        (panel.right() - reset.right()) < px(40.0),
        "{w}: {reset:?} in {panel:?}"
    );
    assert!(!drawn(cx, "discover-advanced-note"));
}

#[gpui::test]
fn the_planned_panel_holds_its_content(cx: &mut TestAppContext) {
    for w in [2560.0, 1280.0, 1000.0, 880.0] {
        for tab in MediaKind::ALL {
            let f = fixture(None, cx);
            anime(&f, 1..=2);
            let (view, _, cx) = beside_sidebar(&f, w, 3000.0, cx);
            view.update(cx, |v, cx| {
                v.set_tab(tab, cx);
                v.toggle_panel(cx);
            });
            settle_in(cx);
            panel_holds_its_content(w, cx);
        }
    }
}

#[gpui::test]
fn reached_with_the_keyboard_a_chip_not_applied_says_why(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    f.fake.set_genres(&[("Drama", false)]);
    f.fake.fail_genres(1);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    view.update(cx, |v, cx| v.update_filters(|f| f.toggle_genre("Drama"), cx));
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, cx| v.chips(cx)[0].look),
        ChipLook::NotRead
    );
    assert!(!drawn(cx, "discover-chip-remove-0-hint"));
    let focus = |key: &str, cx: &mut VisualTestContext| {
        let handle = view.read_with(cx, |v, _| v.hint_focus.get(key).cloned().unwrap());
        // A key pressed first: focus from the keyboard.
        cx.simulate_keystrokes("shift");
        cx.update(|window, cx| handle.focus(window, cx));
        cx.run_until_parked();
    };
    focus("discover-chip-remove-0", cx);
    assert!(drawn(cx, "discover-chip-remove-0-hint"));
    // Under the chip, not over the row.
    let hint = cx.debug_bounds("discover-chip-remove-0-hint").unwrap();
    let chip = cx.debug_bounds("discover-chip-0").unwrap();
    assert!(hint.top() >= chip.bottom(), "{hint:?} {chip:?}");
    // The sliders button, icon only on a wide bar, says what it opens.
    focus("discover-more-filters", cx);
    assert!(drawn(cx, "discover-more-filters-hint"));
    assert!(!drawn(cx, "discover-chip-remove-0-hint"), "one at a time");
}

#[gpui::test]
fn a_studio_collected_by_the_last_run_is_not_read_again(cx: &mut TestAppContext) {
    use crate::services::{
        catalog::{Catalog, inline_runner},
        catalog_cache::DiskCache,
    };
    let dir = tempfile::tempdir().unwrap();
    let kept = |f: &Fixture| {
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        Arc::new(
            Catalog::new(f.fake.clone(), f.shared.clone(), inline_runner(), Arc::new(|| {}))
                .keeping_in(disk),
        )
    };
    let f = fixture(None, cx);
    anime(&f, 1..=6);
    f.fake.put_studio(StudioId(4), vec![vec![2, 4], vec![4, 6]]);
    let open = |f: &Fixture, cx: &mut TestAppContext| {
        let view = headless(f, cx);
        view.update(cx, |v, cx| {
            v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
        });
        show(&view, cx);
        settle(cx);
        view
    };
    // The last run collects the studio's works, to the end.
    f.services.update(cx, |s, _| s.set_catalog(kept(&f)));
    drop(open(&f, cx));
    assert_eq!(f.fake.studio_reads().len(), 2);
    // The last run ends: its catalogue, and the file's lock, go.
    let plain = Catalog::new(f.fake.clone(), f.shared.clone(), inline_runner(), Arc::new(|| {}));
    f.services.update(cx, |s, _| s.set_catalog(Arc::new(plain)));

    // This run, with other filters too: the kept works, no page read.
    f.services.update(cx, |s, _| s.set_catalog(kept(&f)));
    let view = open(&f, cx);
    let mut shown = ids(&view, cx);
    shown.sort_unstable();
    assert_eq!(shown, [2, 4, 6]);
    view.update(cx, |v, cx| v.update_filters(|f| f.formats = vec![MediaFormat::Tv], cx));
    settle(cx);
    assert_eq!(f.fake.studio_reads().len(), 2, "no page read again");
    let sent = last_sent(&f);
    assert_eq!(sent.formats, [MediaFormat::Tv]);
    assert_eq!(sent.ids, Some(vec![RemoteId(2), RemoteId(4), RemoteId(6)]));
}

#[gpui::test]
fn a_studio_collected_only_in_part_is_read_again_by_the_next_run(cx: &mut TestAppContext) {
    use crate::services::{
        catalog::{Catalog, inline_runner},
        catalog_cache::DiskCache,
    };
    let dir = tempfile::tempdir().unwrap();
    let kept = |f: &Fixture| {
        let disk = DiskCache::new(
            storage::CatalogCache::open(dir.path(), storage::CATALOG_CACHE_MAX_BYTES).unwrap(),
        );
        Arc::new(
            Catalog::new(f.fake.clone(), f.shared.clone(), inline_runner(), Arc::new(|| {}))
                .keeping_in(disk),
        )
    };
    let f = fixture(None, cx);
    anime(&f, 1..=6);
    f.fake.put_studio(StudioId(4), vec![vec![2, 4], vec![4, 6]]);
    let open = |f: &Fixture, cx: &mut TestAppContext| {
        let view = headless(f, cx);
        view.update(cx, |v, cx| {
            v.show_filtered(MediaKind::Anime, &DiscoverLink::Studio(studio()), cx);
        });
        show(&view, cx);
        settle(cx);
        view
    };
    f.fake.fail_studio_page(2);
    f.services.update(cx, |s, _| s.set_catalog(kept(&f)));
    drop(open(&f, cx));
    assert_eq!(f.fake.studio_reads().len(), 2, "the second page failed");
    let plain = Catalog::new(f.fake.clone(), f.shared.clone(), inline_runner(), Arc::new(|| {}));
    f.services.update(cx, |s, _| s.set_catalog(Arc::new(plain)));
    f.services.update(cx, |s, _| s.set_catalog(kept(&f)));
    drop(open(&f, cx));
    assert_eq!(
        f.fake.studio_reads().len(),
        4,
        "not kept: both pages read again"
    );
}

/// Draws the frames a pointer event asks for.
fn redraw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
    }
}

fn bounds_of(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector}"))
}

#[gpui::test]
fn a_slider_drag_reads_the_list_once_at_the_release(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-more-filters");
    settle_in(cx);
    let reads = f.fake.browses().len();
    let track = bounds_of(cx, "discover-slider-episodes");
    let y = track.center().y;
    // A knob centre runs a half knob in from each end.
    let at = |frac: f32| track.left() + px(8.0) + (track.size.width - px(16.0)) * frac;
    let lo = bounds_of(cx, "discover-slider-episodes-lo");
    cx.simulate_mouse_down(lo.center(), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    for frac in [0.1, 0.2, 0.3, 0.4] {
        cx.simulate_mouse_move(
            point(at(frac), y),
            Some(MouseButton::Left),
            gpui::Modifiers::none(),
        );
        redraw(cx);
        settle_in(cx);
        let knob = bounds_of(cx, "discover-slider-episodes-lo");
        assert!((knob.center().x - at(frac)).abs() <= px(2.0), "the knob follows");
    }
    // Below the panel, far from the track: still followed.
    cx.simulate_mouse_move(point(at(0.5), px(990.0)), Some(MouseButton::Left), gpui::Modifiers::none());
    redraw(cx);
    settle_in(cx);
    assert!(view.read_with(cx, |v, _| v.filters().advanced.episodes.is_open()), "not set yet");
    assert_eq!(f.fake.browses().len(), reads, "nothing read while dragging");
    cx.simulate_mouse_up(point(at(0.5), px(990.0)), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    settle_in(cx);
    assert_eq!(f.fake.browses().len(), reads + 1, "one read for the drag");
    let set = view.read_with(cx, |v, _| v.filters().advanced.episodes);
    assert_eq!(set.max, None);
    let min = set.min.expect("the low end set");
    assert!((74..=76).contains(&min), "{min}");
    assert_eq!(last_sent(&f).episodes.min, Some(min));
}

#[gpui::test]
fn a_range_knob_stops_at_the_other_and_escape_puts_it_back(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    view.update(cx, |v, cx| {
        v.update_filters(
            |f| {
                f.advanced.years = CountRange {
                    min: Some(1990),
                    max: Some(2000),
                };
            },
            cx,
        );
    });
    click(cx, "discover-more-filters");
    settle_in(cx);
    let track = bounds_of(cx, "discover-slider-years");
    let y = track.center().y;
    // The ends' knobs lie wholly on the track.
    let reads = f.fake.browses().len();
    // The low knob pushed past the high one stops at it.
    let lo = bounds_of(cx, "discover-slider-years-lo");
    cx.simulate_mouse_down(lo.center(), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    cx.simulate_mouse_move(point(track.right(), y), Some(MouseButton::Left), gpui::Modifiers::none());
    redraw(cx);
    let (lo, hi) = (
        bounds_of(cx, "discover-slider-years-lo"),
        bounds_of(cx, "discover-slider-years-hi"),
    );
    assert!((lo.center().x - hi.center().x).abs() <= px(0.5), "stopped at the other");
    // Escape: back where it was, nothing set or read.
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(point(track.right(), y), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.filters().advanced.years),
        CountRange {
            min: Some(1990),
            max: Some(2000)
        }
    );
    assert_eq!(f.fake.browses().len(), reads);
    // Pushed for real, it stops there: one year, both ends.
    let lo = bounds_of(cx, "discover-slider-years-lo");
    cx.simulate_mouse_down(lo.center(), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    cx.simulate_mouse_move(point(track.right(), y), Some(MouseButton::Left), gpui::Modifiers::none());
    redraw(cx);
    cx.simulate_mouse_up(point(track.right(), y), MouseButton::Left, gpui::Modifiers::none());
    redraw(cx);
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.filters().advanced.years),
        CountRange {
            min: Some(2000),
            max: Some(2000)
        }
    );
    assert_eq!(f.fake.browses().len(), reads + 1);
}

#[gpui::test]
fn the_end_knobs_lie_on_their_tracks(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (_, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-more-filters");
    settle_in(cx);
    for id in ["years", "episodes", "duration"] {
        let track = bounds_of(cx, &format!("discover-slider-{id}-track"));
        for end in ["lo", "hi"] {
            let knob = bounds_of(cx, &format!("discover-slider-{id}-{end}"));
            assert!(
                knob.left() >= track.left() - px(0.5) && knob.right() <= track.right() + px(0.5),
                "{id}-{end}: {knob:?} off {track:?}"
            );
        }
    }
    let track = bounds_of(cx, "discover-slider-tag-rank-track");
    let knob = bounds_of(cx, "discover-slider-tag-rank-lo");
    assert!(knob.left() >= track.left() - px(0.5));
}

#[gpui::test]
fn each_range_knob_takes_keys(cx: &mut TestAppContext) {
    let f = fixture(None, cx);
    anime(&f, 1..=2);
    let (view, _, cx) = beside_sidebar(&f, 1600.0, 1000.0, cx);
    click(cx, "discover-more-filters");
    settle_in(cx);
    let lo = view.read_with(cx, |v, _| {
        v.sliders.borrow().get(&Slider::Episodes).cloned().expect("drawn")
    });
    // Focus the low knob, then step.
    cx.update(|w, cx| {
        w.activate_window();
        lo.focus_for_test(0, w, cx);
    });
    cx.simulate_keystrokes("pageup");
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.filters().advanced.episodes.min),
        Some(11)
    );
    // Tab between the knobs is the app root's: the slider's own tests
    // walk it.
    cx.update(|w, cx| lo.focus_for_test(1, w, cx));
    cx.simulate_keystrokes("end");
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.filters().advanced.episodes),
        CountRange {
            min: Some(11),
            max: None
        },
        "the high knob at its end leaves the top open"
    );
    cx.simulate_keystrokes("home");
    settle_in(cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.filters().advanced.episodes.max),
        Some(11),
        "stopped at the low knob"
    );
}
