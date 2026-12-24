// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The catalogue's disk cache, end to end over the fake tracker: what is
//! served without a request, what is read again, and what never mixes.

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tracker::{
    AiringScope, DiscoverFilters, DiscoverList, EpisodeInfo, Error, MediaKind, NextAiring,
    PageRequest, ReleaseStatus, TimeRange, fake::WorkPage, sync::WorkKey as RemoteKey,
};

use super::{
    airing::{AiringState, ScheduleScope, TimeWindow},
    catalog::{Catalog, Clock, Waker, inline_runner, lock, tests::session_of},
    catalog_cache::{DiskCache, ReadKind},
    fake_catalog::CatalogFake,
    session::{Session, SharedSession},
};

/// Now in the tests: a fixed Unix time, moved by hand.
const T0: u64 = 1_900_000_000;

struct Clocked(Arc<Mutex<SystemTime>>);

impl Clocked {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(T0))))
    }

    fn clock(&self) -> Clock {
        let at = Arc::clone(&self.0);
        Arc::new(move || *lock(&at))
    }

    fn advance(&self, by: Duration) {
        *lock(&self.0) += by;
    }
}

fn disk(dir: &Path) -> DiskCache {
    DiskCache::new(storage::CatalogCache::open(dir, storage::CATALOG_CACHE_MAX_BYTES).unwrap())
}

/// A catalogue over `fake`, keeping in `dir`, as one run of the app.
fn run(
    fake: &Arc<CatalogFake>,
    dir: &Path,
    clock: &Clocked,
    session: Option<Session>,
) -> (Arc<Catalog>, SharedSession) {
    let shared = SharedSession::default();
    shared.set(session);
    let catalog = Catalog::new(
        fake.clone(),
        shared.clone(),
        inline_runner(),
        Arc::new(|| {}),
    )
    .keeping_in(disk(dir))
    .with_clock(clock.clock())
    .with_pace(Duration::ZERO);
    (Arc::new(catalog), shared)
}

fn page() -> WorkPage {
    WorkPage {
        episodes: vec![EpisodeInfo {
            number: 1,
            title: Some("A First Morning".into()),
            airing_at: Some(T0 - 86_400),
        }],
        ..WorkPage::default()
    }
}

fn fixture() -> (Arc<CatalogFake>, RemoteKey, tempfile::TempDir, Clocked) {
    let fake = Arc::new(CatalogFake::new());
    let key = fake.put_work(MediaKind::Anime, 1, "Kite Season", false);
    fake.put_page(1, page());
    fake.put_airing(1, 3, T0 + 3600);
    fake.set_genres(&[("Drama", false)]);
    (fake, key, tempfile::tempdir().unwrap(), Clocked::new())
}

/// Every kept kind of read, as the screens make them.
fn read_everything(c: &Catalog, key: RemoteKey) {
    c.details_tagged(key).0.unwrap();
    c.facts_tagged(key).0.unwrap();
    c.characters_tagged(key, PageRequest::first(25)).0.unwrap();
    c.staff_tagged(key, PageRequest::first(25)).0.unwrap();
    c.episodes_tagged(key).0.unwrap();
    let filters = DiscoverFilters::default();
    c.browse_mixed(DiscoverList::Trending, &filters, PageRequest::first(20))
        .0
        .unwrap();
    c.browse(
        MediaKind::Anime,
        DiscoverList::Upcoming,
        &filters,
        PageRequest::first(20),
    )
    .0
    .unwrap();
    c.airing_fetch(
        &AiringScope::All,
        TimeRange {
            start: T0,
            end: T0 + 86_400,
        },
    )
    .0
    .unwrap();
    c.genres().unwrap();
    c.tags().unwrap();
}

#[test]
fn a_second_start_with_a_warm_cache_asks_the_tracker_nothing() {
    let (fake, key, dir, clock) = fixture();
    let (first, _) = run(&fake, dir.path(), &clock, None);
    read_everything(&first, key);
    let cold = first.requests().total();
    assert_eq!(cold, 10, "{:?}", first.requests().all());
    drop(first);

    let calls = fake.calls().len();
    let (second, _) = run(&fake, dir.path(), &clock, None);
    // What a screen draws on its first frame is there before any read.
    assert!(second.peek_details(key).is_some_and(|k| k.fresh));
    assert!(second.peek_episodes(key).is_some_and(|k| k.fresh));
    read_everything(&second, key);
    assert_eq!(
        second.requests().total(),
        0,
        "{:?}",
        second.requests().all()
    );
    assert_eq!(fake.calls().len(), calls, "no call reached the tracker");
}

#[test]
fn a_stale_answer_is_read_again_and_replaced() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    let before = c.details_tagged(key).0.unwrap();
    fake.edit_card(1, |card| card.average_score = Some(91));
    clock.advance(Duration::from_mins(30));
    assert_eq!(c.details_tagged(key).0.unwrap(), before, "still fresh");
    assert_eq!(c.requests().of(ReadKind::WorkPage), 1);
    clock.advance(Duration::from_mins(31));
    assert!(c.peek_details(key).is_some_and(|k| !k.fresh));
    let after = c.details_tagged(key).0.unwrap();
    assert_eq!(after.card.average_score, Some(91));
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
    let kept = c.peek_details(key).unwrap();
    assert!(kept.fresh);
    assert_eq!(kept.value.card.average_score, Some(91));
}

#[test]
fn a_finished_work_stays_fresh_for_a_day() {
    let (fake, key, dir, clock) = fixture();
    fake.edit_card(1, |card| card.status = Some(ReleaseStatus::Finished));
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    clock.advance(Duration::from_hours(23));
    c.details_tagged(key).0.unwrap();
    c.facts_tagged(key).0.unwrap();
    clock.advance(Duration::from_hours(2));
    c.details_tagged(key).0.unwrap();
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

#[test]
fn offline_the_stale_answer_is_served_silently() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    let before = c.details_tagged(key).0.unwrap();
    clock.advance(Duration::from_hours(2));
    fake.fail_next(Error::Transport("offline".into()));
    let (got, _) = c.details_tagged(key);
    assert_eq!(got.unwrap(), before);
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2, "it did try");
    // And it is still stale: the next read tries again.
    assert!(c.peek_details(key).is_some_and(|k| !k.fresh));
    // Nothing kept and offline: the error.
    fake.fail_next(Error::Transport("offline".into()));
    let other = fake.put_work(MediaKind::Anime, 2, "Night Garden", false);
    assert!(c.details_tagged(other).0.is_err());
}

#[test]
fn a_work_gone_from_the_tracker_is_forgotten() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    clock.advance(Duration::from_hours(2));
    fake.fail_next(Error::NotFound);
    assert!(matches!(c.details_tagged(key).0, Err(Error::NotFound)));
    assert!(c.peek_details(key).is_none());
}

#[test]
fn accounts_and_policies_never_see_each_others_answers() {
    let (fake, key, dir, clock) = fixture();
    let (c, shared) = run(&fake, dir.path(), &clock, Some(session_of(7, Some(true))));
    c.details_tagged(key).0.unwrap();
    assert_eq!(c.requests().of(ReadKind::WorkPage), 1);
    for other in [
        None,
        Some(session_of(8, Some(true))),
        Some(session_of(7, Some(false))),
    ] {
        shared.set(other);
        assert!(c.peek_details(key).is_none());
        c.details_tagged(key).0.unwrap();
    }
    assert_eq!(c.requests().of(ReadKind::WorkPage), 4, "one each");
    shared.set(Some(session_of(7, Some(true))));
    c.details_tagged(key).0.unwrap();
    assert_eq!(
        c.requests().of(ReadKind::WorkPage),
        4,
        "the first one's, kept"
    );
}

#[test]
fn the_list_entry_is_never_kept() {
    let (fake, key, dir, clock) = fixture();
    fake.edit_work(1, |d| {
        d.list_entry = Some(tracker::fake::entry(
            MediaKind::Anime,
            1,
            "Kite Season",
            tracker::ListStatus::Current,
            4,
        ));
    });
    let (c, _) = run(&fake, dir.path(), &clock, Some(session_of(7, None)));
    let read = c.details_tagged(key).0.unwrap();
    assert!(read.list_entry.is_some(), "the read itself has it");
    assert_eq!(c.peek_details(key).unwrap().value.list_entry, None);
    assert_eq!(c.details_tagged(key).0.unwrap().list_entry, None);
    // Nor anything of it on disk.
    let bytes: Vec<u8> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .flat_map(|f| std::fs::read(f.path()).unwrap_or_default())
        .collect();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("Current"), "no list status on disk");
    assert!(!text.contains("FICTIONAL"), "no token on disk");
}

#[test]
fn search_always_asks_the_tracker_and_expires_changed_pages() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    c.search(MediaKind::Anime, "kite").unwrap();
    c.search(MediaKind::Anime, "kite").unwrap();
    assert_eq!(c.requests().of(ReadKind::Search), 2, "never from the disk");
    assert!(c.peek_details(key).is_some_and(|k| k.fresh), "unchanged");

    fake.edit_card(1, |card| {
        card.next_airing = Some(NextAiring {
            episode: 4,
            airing_at: T0 + 7200,
        });
    });
    let hit = c.search(MediaKind::Anime, "kite").unwrap();
    assert_eq!(hit.items[0].next_airing.unwrap().episode, 4);
    assert!(
        c.peek_details(key).is_some_and(|k| !k.fresh),
        "changed: stale"
    );
    let page = c.details_tagged(key).0.unwrap();
    assert_eq!(page.card.next_airing.unwrap().episode, 4);
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

#[test]
fn a_passed_airing_time_makes_the_page_stale_at_once() {
    let (fake, key, dir, clock) = fixture();
    fake.edit_card(1, |card| {
        card.next_airing = Some(NextAiring {
            episode: 3,
            airing_at: T0 + 600,
        });
    });
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    c.episodes_tagged(key).0.unwrap();
    clock.advance(Duration::from_mins(5));
    assert!(c.peek_details(key).is_some_and(|k| k.fresh));
    // The episode aired ten minutes in; a minute later it is read again,
    // long before the hour is up.
    clock.advance(Duration::from_mins(7));
    assert!(c.peek_details(key).is_some_and(|k| !k.fresh));
    fake.edit_card(1, |card| {
        card.next_airing = Some(NextAiring {
            episode: 4,
            airing_at: T0 + 600 + 7 * 86_400,
        });
    });
    let page = c.details_tagged(key).0.unwrap();
    assert_eq!(page.card.next_airing.unwrap().episode, 4);
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

#[test]
fn a_schedule_of_ones_own_works_is_read_again_once_an_episode_airs() {
    let (fake, _, dir, clock) = fixture();
    fake.put_airing(1, 2, T0 + 1200);
    let (c, _) = run(&fake, dir.path(), &clock, None);
    let range = TimeRange {
        start: T0,
        end: T0 + 86_400,
    };
    let mine = AiringScope::Media(vec![tracker::RemoteId(1)]);
    c.airing_fetch(&mine, range).0.unwrap();
    c.airing_fetch(&AiringScope::All, range).0.unwrap();
    clock.advance(Duration::from_mins(19));
    assert!(c.peek_airing(&mine, range).is_some_and(|k| k.fresh));
    // The episode at 20 min has aired by 25: the own works' read is
    // stale; the whole schedule's lives out its hour.
    clock.advance(Duration::from_mins(6));
    assert!(c.peek_airing(&mine, range).is_some_and(|k| !k.fresh));
    assert!(
        c.peek_airing(&AiringScope::All, range)
            .is_some_and(|k| k.fresh)
    );
    c.airing_fetch(&mine, range).0.unwrap();
    assert_eq!(c.requests().of(ReadKind::Airing), 3);
}

#[test]
fn stale_pages_are_checked_in_one_request_and_only_changed_ones_read() {
    let fake = Arc::new(CatalogFake::new());
    let keys: Vec<RemoteKey> = (1..=3)
        .map(|i| fake.put_work(MediaKind::Anime, i, &format!("Work {i}"), false))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let clock = Clocked::new();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    for k in &keys {
        c.details_tagged(*k).0.unwrap();
    }
    // A fresh page is not asked about.
    assert_eq!(c.revalidate_details(&keys).checked, 0);
    assert_eq!(c.requests().of(ReadKind::Versions), 0);
    clock.advance(Duration::from_hours(2));
    // Work 2 changed on the tracker; work 3 is not on the tracker's
    // answer (undated) and waits to be shown.
    fake.edit_work(2, |d| {
        d.updated_at = Some(5);
        d.synopsis = Some("A new synopsis.".into());
    });
    fake.edit_work(3, |d| d.updated_at = None);
    let pages = c.requests().of(ReadKind::WorkPage);
    let done = c.revalidate_details(&keys);
    assert_eq!(done.checked, 3);
    assert_eq!(done.version_requests, 1);
    assert_eq!(done.unchanged, 1);
    assert_eq!(done.refetched, 1);
    assert_eq!(c.requests().of(ReadKind::Versions), 1);
    assert_eq!(
        c.requests().of(ReadKind::WorkPage),
        pages + 1,
        "one read, not three"
    );
    assert!(
        c.peek_details(keys[0]).is_some_and(|k| k.fresh),
        "unchanged: fresh"
    );
    let two = c.peek_details(keys[1]).unwrap();
    assert!(two.fresh);
    assert_eq!(two.value.synopsis.as_deref(), Some("A new synopsis."));
    assert!(c.peek_details(keys[2]).is_some_and(|k| !k.fresh));

    // Many works go fifty to a request.
    let many: Vec<RemoteKey> = (10..130)
        .map(|i| fake.put_work(MediaKind::Anime, i, "Many", false))
        .collect();
    for k in &many {
        c.details_tagged(*k).0.unwrap();
    }
    clock.advance(Duration::from_hours(2));
    let done = c.revalidate_details(&many);
    assert_eq!(done.version_requests, 3);
    assert_eq!(done.unchanged, 120);
}

#[test]
fn clearing_the_cache_makes_the_next_reads_ask() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    assert!(c.cache_size() > 0);
    c.clear_cache().unwrap();
    assert!(c.peek_details(key).is_none());
    c.details_tagged(key).0.unwrap();
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

#[test]
fn a_damaged_cache_is_started_again_and_reads_go_on() {
    let (fake, key, dir, clock) = fixture();
    std::fs::write(dir.path().join("catalog.sqlite3"), vec![0x5a; 8192]).unwrap();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    assert!(c.peek_details(key).is_some());
}

#[test]
fn without_a_disk_every_read_asks_as_before() {
    let (fake, key, _dir, _clock) = fixture();
    let c = super::catalog::tests::catalog(&fake, None);
    c.details_tagged(key).0.unwrap();
    c.details_tagged(key).0.unwrap();
    assert!(c.peek_details(key).is_none());
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

/// A waker that records the times asked for.
fn recorder() -> (Waker, Arc<Mutex<Vec<u64>>>) {
    let asked: Arc<Mutex<Vec<u64>>> = Arc::default();
    let a = Arc::clone(&asked);
    let waker: Waker = Arc::new(move |at: SystemTime, _| {
        lock(&a).push(super::catalog::unix(at));
    });
    (waker, asked)
}

fn schedule_run(
    fake: &Arc<CatalogFake>,
    dir: &Path,
    clock: &Clocked,
) -> (Arc<Catalog>, Arc<Mutex<Vec<u64>>>) {
    let (waker, asked) = recorder();
    let catalog = Catalog::new(
        fake.clone(),
        SharedSession::default(),
        inline_runner(),
        Arc::new(|| {}),
    )
    .keeping_in(disk(dir))
    .with_clock(clock.clock())
    .with_waker(waker);
    (Arc::new(catalog), asked)
}

fn day() -> TimeWindow {
    TimeWindow {
        from: UNIX_EPOCH + Duration::from_secs(T0),
        until: UNIX_EPOCH + Duration::from_secs(T0 + 86_400),
    }
}

#[test]
fn the_schedule_draws_what_the_last_run_read_on_its_first_call() {
    let (fake, key, dir, clock) = fixture();
    let mine = ScheduleScope::Works(vec![key]);
    let (first, _) = schedule_run(&fake, dir.path(), &clock);
    assert_eq!(first.airing_view(&mine, day()).state, AiringState::Loading);
    assert_eq!(first.airing_view(&mine, day()).episodes.len(), 1);
    drop(first);

    let (second, _) = schedule_run(&fake, dir.path(), &clock);
    let v = second.airing_view(&mine, day());
    assert_eq!(v.state, AiringState::Ready, "fresh on disk: shown at once");
    assert_eq!(v.episodes.len(), 1);
    assert_eq!(second.requests().total(), 0);

    // A later start, past its time to live: shown at once, read again.
    drop(second);
    clock.advance(Duration::from_mins(50));
    fake.put_airing(1, 4, T0 + 7200);
    let (third, _) = schedule_run(&fake, dir.path(), &clock);
    let window = TimeWindow {
        from: UNIX_EPOCH + Duration::from_secs(T0 + 3000),
        until: UNIX_EPOCH + Duration::from_secs(T0 + 86_400),
    };
    let v = third.airing_view(&mine, window);
    assert_eq!(v.episodes.len(), 1, "the kept answer, at once");
    assert_eq!(
        third.requests().of(ReadKind::Airing),
        0,
        "fresh until 61 min"
    );
    clock.advance(Duration::from_mins(12));
    third.airing_view(&mine, window);
    assert_eq!(
        third.requests().of(ReadKind::Airing),
        1,
        "aired: read again"
    );
    let v = third.airing_view(&mine, window);
    let numbers: Vec<u32> = v.episodes.iter().map(|e| e.airing.episode).collect();
    assert_eq!(numbers, [3, 4]);
}

#[test]
fn the_screens_are_woken_a_minute_after_each_episode_shown_airs() {
    let (fake, key, dir, clock) = fixture();
    fake.put_airing(1, 4, T0 + 13 * 3600);
    let (c, asked) = schedule_run(&fake, dir.path(), &clock);
    let mine = ScheduleScope::Works(vec![key]);
    c.airing_view(&mine, day());
    c.airing_view(&mine, day());
    c.airing_view(&mine, day());
    // The next one, once; the one past the horizon waits.
    assert_eq!(*lock(&asked), [T0 + 3600 + 60]);
    clock.advance(Duration::from_mins(62));
    c.airing_view(&mine, day());
    c.airing_view(&mine, day());
    assert_eq!(*lock(&asked), [T0 + 3600 + 60, T0 + 13 * 3600 + 60]);
}

#[test]
fn different_filter_sets_never_share_a_key() {
    use tracker::{
        DiscoverSort, MediaFormat, ReleaseStatus as Status, Season, SeasonYear, TitleOrder,
    };
    let base = DiscoverFilters::default();
    let with = |f: fn(&mut DiscoverFilters)| {
        let mut x = base.clone();
        f(&mut x);
        x
    };
    let sets = [
        base.clone(),
        with(|f| f.genres = vec!["Drama".into()]),
        with(|f| f.genres = vec!["Comedy".into()]),
        with(|f| f.genres = vec!["Drama".into(), "Comedy".into()]),
        with(|f| f.tags = vec!["Drama".into()]),
        with(|f| f.search = Some("Drama".into())),
        with(|f| f.search = Some(String::new())),
        with(|f| f.sort = Some(DiscoverSort::Score)),
        with(|f| f.sort = Some(DiscoverSort::Title(TitleOrder::Native))),
        with(|f| f.sort = Some(DiscoverSort::Title(TitleOrder::English))),
        with(|f| f.format = Some(MediaFormat::Tv)),
        with(|f| f.status = Some(Status::Releasing)),
        with(|f| f.year = Some(2031)),
        with(|f| f.season = Some(Season::Spring)),
        with(|f| {
            f.year = Some(2031);
            f.season = Some(Season::Spring);
        }),
    ];
    let tag = super::catalog::ReadTag::anonymous();
    let page = PageRequest::first(20);
    let mut keys = std::collections::BTreeSet::new();
    let mut n = 0;
    for filters in &sets {
        for kind in [None, Some(MediaKind::Anime), Some(MediaKind::Manga)] {
            for list in [
                DiscoverList::Browse,
                DiscoverList::Upcoming,
                DiscoverList::PopularInSeason(SeasonYear {
                    season: Season::Fall,
                    year: 2031,
                }),
            ] {
                for p in [page, page.next()] {
                    keys.insert(super::catalog::browse_key(kind, list, filters, p).stored(tag));
                    n += 1;
                }
            }
        }
    }
    assert_eq!(keys.len(), n, "every read its own key");
}

#[test]
fn a_discover_text_search_is_never_kept() {
    let (fake, _, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    let filters = DiscoverFilters {
        search: Some("kite".into()),
        ..DiscoverFilters::default()
    };
    let list = DiscoverList::Trending;
    for _ in 0..2 {
        c.browse(MediaKind::Anime, list, &filters, PageRequest::first(20))
            .0
            .unwrap();
    }
    assert_eq!(
        c.requests().of(ReadKind::Search),
        2,
        "the tracker each time"
    );
    assert_eq!(c.requests().total(), 2, "{:?}", c.requests().all());
    assert!(
        c.peek_browse(
            Some(MediaKind::Anime),
            list,
            &filters,
            PageRequest::first(20)
        )
        .is_none()
    );
    // Nor written under the key it would have: the same filters without
    // the text are read as before.
    let plain = DiscoverFilters::default();
    c.browse(MediaKind::Anime, list, &plain, PageRequest::first(20))
        .0
        .unwrap();
    c.browse(MediaKind::Anime, list, &plain, PageRequest::first(20))
        .0
        .unwrap();
    assert_eq!(c.requests().total(), 3, "the plain list kept");
}

#[test]
fn an_answer_to_a_refused_token_is_kept_as_anonymous() {
    let (fake, key, dir, clock) = fixture();
    let (c, shared) = run(&fake, dir.path(), &clock, Some(session_of(7, Some(true))));
    fake.fail_next(Error::Unauthorized);
    let (_, used) = c.details_tagged(key);
    assert_eq!(used.viewer, None, "read anonymously");
    assert!(c.peek_details(key).is_none(), "not the account's");
    shared.set(None);
    assert!(c.peek_details(key).is_some_and(|k| k.fresh), "anonymous");
}

#[test]
fn an_episode_that_aired_makes_a_check_read_the_page_whatever_its_version() {
    let (fake, key, dir, clock) = fixture();
    fake.edit_card(1, |card| {
        card.next_airing = Some(NextAiring {
            episode: 3,
            airing_at: T0 + 600,
        });
    });
    let (c, _) = run(&fake, dir.path(), &clock, None);
    c.details_tagged(key).0.unwrap();
    clock.advance(Duration::from_mins(12));
    // Same version on the tracker, but the episode aired.
    let done = c.revalidate_details(&[key]);
    assert_eq!((done.unchanged, done.refetched), (0, 1));
    assert_eq!(c.requests().of(ReadKind::WorkPage), 2);
}

#[test]
fn a_check_answered_for_another_session_changes_nothing() {
    let (fake, key, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, Some(session_of(7, Some(true))));
    c.details_tagged(key).0.unwrap();
    clock.advance(Duration::from_hours(2));
    // The token is refused: the versions come back anonymous.
    fake.fail_next(Error::Unauthorized);
    let done = c.revalidate_details(&[key]);
    assert_eq!(done.version_requests, 1);
    assert_eq!((done.checked, done.unchanged, done.refetched), (0, 0, 0));
    assert!(c.peek_details(key).is_some_and(|k| !k.fresh), "still stale");
}

#[test]
fn one_check_reads_at_most_ten_changed_pages() {
    let fake = Arc::new(CatalogFake::new());
    let keys: Vec<RemoteKey> = (1..=25)
        .map(|i| fake.put_work(MediaKind::Anime, i, "Many", false))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let clock = Clocked::new();
    let (c, _) = run(&fake, dir.path(), &clock, None);
    for k in &keys {
        c.details_tagged(*k).0.unwrap();
    }
    clock.advance(Duration::from_hours(2));
    for i in 1..=25 {
        fake.edit_work(i, |d| d.updated_at = Some(9));
    }
    let pages = c.requests().of(ReadKind::WorkPage);
    let done = c.revalidate_details(&keys);
    assert_eq!(done.refetched, super::catalog::MAX_REFETCH_PER_PASS);
    assert_eq!(done.deferred, 15);
    assert_eq!(c.requests().of(ReadKind::WorkPage), pages + 10);
    // The next check goes on with the rest.
    let done = c.revalidate_details(&keys);
    assert_eq!((done.unchanged, done.refetched, done.deferred), (0, 10, 5));
}

#[test]
fn signing_out_forgets_the_accounts_answers_and_keeps_the_public_ones() {
    let (fake, key, dir, clock) = fixture();
    let (c, shared) = run(&fake, dir.path(), &clock, Some(session_of(7, Some(true))));
    let mine = AiringScope::Media(vec![tracker::RemoteId(1)]);
    let range = TimeRange {
        start: T0,
        end: T0 + 86_400,
    };
    c.details_tagged(key).0.unwrap();
    c.airing_fetch(&mine, range).0.unwrap();
    shared.set(None);
    c.details_tagged(key).0.unwrap();
    c.genres().unwrap();
    shared.set(Some(session_of(7, Some(true))));
    let account = super::catalog_cache::owner_of(c.tag()).unwrap();
    shared.set(None);
    // The account's rows say whose they are, not who: a digest.
    let raw = std::fs::read(dir.path().join("catalog.sqlite3")).unwrap_or_default();
    assert!(!String::from_utf8_lossy(&raw).contains("example-reader"));
    assert_eq!(account.len(), 32);

    c.forget_accounts();
    assert!(c.peek_details(key).is_some_and(|k| k.fresh), "public stays");
    shared.set(Some(session_of(7, Some(true))));
    assert!(c.peek_details(key).is_none(), "the account's page is gone");
    assert!(c.peek_airing(&mine, range).is_none(), "and its schedule");
    shared.set(None);
    let before = c.requests().total();
    c.genres().unwrap();
    assert_eq!(c.requests().total(), before, "public, kept");
}

#[test]
fn a_large_kept_schedule_is_read_off_the_ui_thread() {
    let (fake, key, dir, clock) = fixture();
    // Enough episodes for the kept answer to pass the inline limit.
    for i in 2..=900 {
        fake.put_work(MediaKind::Anime, i, &"Long Title ".repeat(4), false);
        fake.put_airing(i, 1, T0 + 60 * i);
    }
    let mine = ScheduleScope::Works(vec![key]);
    let all = ScheduleScope::Everything;
    let (first, _) = schedule_run(&fake, dir.path(), &clock);
    first.airing_view(&all, day());
    first.airing_view(&mine, day());
    drop(first);

    let jobs: Arc<Mutex<Vec<super::catalog::Job>>> = Arc::default();
    let q = Arc::clone(&jobs);
    let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = Arc::clone(&notified);
    let c = Arc::new(
        Catalog::new(
            fake.clone(),
            SharedSession::default(),
            Arc::new(move |job| lock(&q).push(job)),
            Arc::new(move || {
                n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }),
        )
        .keeping_in(disk(dir.path()))
        .with_clock(clock.clock())
        .with_waker(recorder().0),
    );
    // Small: drawn on the first call.
    assert_eq!(c.airing_view(&mine, day()).state, AiringState::Ready);
    assert!(lock(&jobs).is_empty());
    // Large: not on this call, and no fetch either; it is read on the
    // runner, and the screens are told.
    let v = c.airing_view(&all, day());
    assert_eq!(v.episodes.len(), 0);
    assert_eq!(lock(&jobs).len(), 1);
    c.airing_view(&all, day());
    assert_eq!(lock(&jobs).len(), 1, "asked once");
    for job in std::mem::take(&mut *lock(&jobs)) {
        job();
    }
    assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 1);
    let v = c.airing_view(&all, day());
    assert_eq!(v.state, AiringState::Ready);
    assert!(v.episodes.len() > 800);
    assert_eq!(c.requests().total(), 0, "{:?}", c.requests().all());
}

#[test]
fn a_seed_dropped_unrun_lets_the_schedule_be_fetched() {
    let (fake, _, dir, clock) = fixture();
    for i in 2..=900 {
        fake.put_work(MediaKind::Anime, i, &"Long Title ".repeat(4), false);
        fake.put_airing(i, 1, T0 + 60 * i);
    }
    let (first, _) = schedule_run(&fake, dir.path(), &clock);
    first.airing_view(&ScheduleScope::Everything, day());
    drop(first);
    let given = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let g = Arc::clone(&given);
    let runner: super::catalog::Runner = Arc::new(move |job: super::catalog::Job| {
        g.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(job);
    });
    let dropped = Arc::new(
        Catalog::new(
            fake.clone(),
            SharedSession::default(),
            runner,
            Arc::new(|| {}),
        )
        .keeping_in(disk(dir.path()))
        .with_clock(clock.clock())
        .with_waker(recorder().0),
    );
    dropped.airing_view(&ScheduleScope::Everything, day());
    dropped.airing_view(&ScheduleScope::Everything, day());
    assert_eq!(
        given.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "the request was let go: asked again"
    );
}

#[test]
fn the_screens_are_woken_for_an_episode_twelve_hours_on_but_not_later() {
    let (fake, _, dir, clock) = fixture();
    let at_horizon = fake.put_work(MediaKind::Anime, 2, "Harbour Lights", false);
    let past_it = fake.put_work(MediaKind::Anime, 3, "Paper Cranes", false);
    fake.put_airing(2, 1, T0 + 12 * 3600);
    fake.put_airing(3, 1, T0 + 12 * 3600 + 1);
    let (c, asked) = schedule_run(&fake, dir.path(), &clock);
    for _ in 0..2 {
        c.airing_view(&ScheduleScope::Works(vec![at_horizon]), day());
    }
    assert_eq!(*lock(&asked), [T0 + 12 * 3600 + 60], "at the horizon");
    for _ in 0..2 {
        c.airing_view(&ScheduleScope::Works(vec![past_it]), day());
    }
    assert_eq!(lock(&asked).len(), 1, "a second past it waits");
}

#[test]
fn a_list_of_ids_goes_into_the_key_as_a_digest_of_the_set() {
    use tracker::RemoteId;
    let key = |ids: Option<Vec<u64>>| {
        let filters = DiscoverFilters {
            ids: ids.map(|ids| ids.into_iter().map(RemoteId).collect()),
            ..DiscoverFilters::default()
        };
        super::catalog::browse_key(
            Some(MediaKind::Anime),
            DiscoverList::Browse,
            &filters,
            PageRequest::first(20),
        )
        .canonical(super::catalog::ReadTag::anonymous())
    };
    let many: Vec<u64> = (1..=2000).collect();
    let mut shuffled = many.clone();
    shuffled.reverse();
    let long = key(Some(many.clone()));
    assert!(long.len() < 1000, "{} bytes", long.len());
    assert_eq!(long, key(Some(shuffled)), "the same set, any order");
    assert_ne!(long, key(Some(many[1..].to_vec())), "another set");
    assert_ne!(key(Some(Vec::new())), key(None), "none is not no filter");
}

#[test]
fn a_list_narrowed_by_the_users_lists_is_never_kept() {
    let (fake, _, dir, clock) = fixture();
    let (c, _) = run(&fake, dir.path(), &clock, Some(session_of(7, Some(true))));
    let filters = DiscoverFilters {
        on_list: Some(false),
        ..DiscoverFilters::default()
    };
    let page = PageRequest::first(20);
    for _ in 0..2 {
        c.browse(MediaKind::Anime, DiscoverList::Browse, &filters, page)
            .0
            .unwrap();
    }
    assert_eq!(c.requests().total(), 2, "the tracker each time");
    assert!(
        c.peek_browse(Some(MediaKind::Anime), DiscoverList::Browse, &filters, page)
            .is_none()
    );
}

#[test]
fn a_season_chain_is_kept_and_served_offline() {
    let (fake, _, dir, clock) = fixture();
    let season = |id, episodes| tracker::ChainWork {
        id: tracker::RemoteId(id),
        format: Some(tracker::MediaFormat::Tv),
        status: Some(ReleaseStatus::Finished),
        episodes: Some(episodes),
        season: None,
        season_year: None,
        adult: Some(false),
    };
    fake.put_seasons(&[season(11, 12), season(12, 12)]);
    let (c, _) = run(&fake, dir.path(), &clock, None);
    let chain = c.season_chain(tracker::RemoteId(12)).unwrap();
    assert_eq!(chain.entries.len(), 2);
    assert_eq!(c.requests().of(ReadKind::SeasonChain), 1);
    // Read again: kept, and kept on disk for the next run.
    assert_eq!(c.season_chain(tracker::RemoteId(12)).unwrap(), chain);
    assert_eq!(c.requests().of(ReadKind::SeasonChain), 1);
    drop(c);
    clock.advance(Duration::from_hours(72));
    let (offline, _) = run(&fake, dir.path(), &clock, None);
    fake.fail_next(Error::Transport("offline".into()));
    assert_eq!(offline.season_chain(tracker::RemoteId(12)).unwrap(), chain);
    // Another work's chain is its own read.
    fake.fail_next(Error::Transport("offline".into()));
    assert!(offline.season_chain(tracker::RemoteId(11)).is_err());
}
