// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use parser::matching::Ownership;
use sources::{FeedConfig, fake::FakeFeed, fake::release};
use tracker::secret::{Unavailable, fake::Fake};

use super::*;
use crate::feeds::{
    FeedDraft, FeedKind, FeedMedia, FeedsStore, KeyEdit,
    keys::tests::{key, keys},
};

/// A feeds service over a file in a new folder and the fake keyring,
/// where each feed added is a [`FakeFeed`] of its own.
pub(crate) struct Feeds {
    pub(crate) service: FeedsService,
    pub(crate) keyring: Fake,
    fakes: Arc<Mutex<HashMap<String, Arc<FakeFeed>>>>,
    _dir: tempfile::TempDir,
}

pub(crate) const PLAIN: &str = "https://feed.example.test/rss?q={query}";
pub(crate) const KEYED: &str = "https://feed.example.test/api?t=search&q={query}&apikey={apikey}";

impl Feeds {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feeds.toml");
        let keyring = Fake::default();
        let fakes: Arc<Mutex<HashMap<String, Arc<FakeFeed>>>> = Arc::default();
        let service = {
            let (keyring, fakes) = (keyring.clone(), fakes.clone());
            FeedsService::new(
                move || FeedsStore::load(path.clone()),
                move || keys(&keyring),
                move |config: FeedConfig| -> Result<Arc<dyn sources::Feed>, SearchError> {
                    let fakes = fakes.lock().unwrap();
                    let feed = fakes
                        .get(&config.name)
                        .unwrap_or_else(|| panic!("no fake feed named {}", config.name));
                    Ok(feed.clone())
                },
            )
        };
        Self {
            service,
            keyring,
            fakes,
            _dir: dir,
        }
    }

    /// Adds a manga feed named `name` at `url` (with a key when it takes
    /// one), and returns its fake.
    pub(crate) fn add(&self, name: &str, url: &str) -> (FeedId, Arc<FakeFeed>) {
        self.add_for(name, url, &[FeedMedia::Manga])
    }

    /// Adds a feed searched for `media`, as [`Feeds::add`] does.
    pub(crate) fn add_for(
        &self,
        name: &str,
        url: &str,
        media: &[FeedMedia],
    ) -> (FeedId, Arc<FakeFeed>) {
        let draft = FeedDraft {
            name: name.into(),
            kind: FeedKind::Torznab,
            url: url.into(),
            categories: Vec::new(),
            enabled: true,
            media: media.to_vec(),
        };
        let edit = if url.contains("{apikey}") {
            KeyEdit::Set(key())
        } else {
            KeyEdit::Keep
        };
        let id = self.service.save(None, &draft, edit).unwrap().id;
        let fake = Arc::new(FakeFeed::new(id.as_str(), name));
        self.fakes
            .lock()
            .unwrap()
            .insert(name.to_owned(), fake.clone());
        (id, fake)
    }
}

pub(crate) fn titles(main: &str) -> MatchTitles {
    MatchTitles {
        romaji: Some(main.to_owned()),
        english: None,
        native: None,
        synonyms: vec!["Sample Synonym".to_owned()],
    }
}

fn search(feeds: &Feeds, query: &str) -> Results {
    let work = work(&titles("Example Manga"));
    let mut results = Results::default();
    run(
        &feeds.service,
        FeedMedia::Manga,
        query,
        &work,
        &Cancel::default(),
        |u| {
            results.apply(u);
        },
    );
    results
}

#[test]
fn releases_are_read_scored_and_grouped_by_what_they_cover() {
    let feeds = Feeds::new();
    let (a_id, a) = feeds.add("Feed A", PLAIN);
    let (_, b) = feeds.add("Feed B", PLAIN);
    a.put([
        release("x", "Example Manga v01-03", 10),
        release("x", "Example Manga v04", 3),
        release("x", "Example Manga Gaiden v01", 2),
        release("x", "Other Story v01", 4),
    ]);
    b.put([
        release("x", "[Group] Example Manga v01-03 (Digital)", 30),
        release("x", "Sample Synonym v05", 5),
    ]);
    // The query is what the feeds are asked; every title scores.
    let results = search(&feeds, "  Example Manga ");
    assert_eq!(a.queries()[0].text, "Example Manga");
    assert!(!results.running());
    let rows = results.feeds.clone().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].state, FeedState::Done(3));
    assert_eq!(rows[1].state, FeedState::Done(1));
    // The fake answers by query words: "Sample Synonym" is not asked.
    let found_b: Vec<_> = results.found.iter().filter(|f| f.feed != a_id).collect();
    assert_eq!(found_b.len(), 1);

    let have = Holdings {
        volumes: [Number::whole(1), Number::whole(2)].into(),
        chapters: std::collections::BTreeSet::default(),
    };
    let groups = results.groups(false, &have);
    let label = |g: &Group| g.coverage.volumes.map(|r| (r.start.whole, r.end.whole));
    assert_eq!(
        groups.iter().map(label).collect::<Vec<_>>(),
        [Some((1, 3)), Some((4, 4))]
    );
    // Two releases cover volumes 1 to 3; volumes 1 and 2 are on disk.
    assert_eq!(groups[0].items.len(), 2);
    assert_eq!(groups[0].comparison.ownership, Ownership::PartlyNew);
    assert_eq!(groups[1].comparison.ownership, Ownership::New);
    // The side story is a weak match, shown only on request.
    assert_eq!(results.weak(), 1);
    assert_eq!(results.strong(), 3);
    let with_weak = results.groups(true, &have);
    assert_eq!(with_weak.len(), 3);
    // The pick names the feed it came from.
    let best = &results.found[groups[1].best()];
    let pick = Picked::of(best);
    assert_eq!(pick.feed, a_id);
    assert_eq!(pick.link, best.release.link);
}

#[test]
fn a_feed_that_fails_or_cannot_open_is_said_and_others_still_answer() {
    let feeds = Feeds::new();
    let (_, ok) = feeds.add("Works", PLAIN);
    let (_, bad) = feeds.add("Fails", PLAIN);
    let (_, keyed) = feeds.add("Keyed", KEYED);
    ok.put([release("x", "Example Manga v01", 1)]);
    bad.set_error(Some(SearchError::Timeout));
    keyed.put([release("x", "Example Manga v02", 2)]);

    // A locked keyring says so; it is not a missing key.
    feeds.keyring.go_down(Some(Unavailable::Locked));
    let results = search(&feeds, "Example Manga");
    let states: Vec<_> = results
        .feeds
        .unwrap()
        .into_iter()
        .map(|r| (r.name, r.state))
        .collect();
    assert_eq!(
        states,
        [
            ("Works".to_owned(), FeedState::Done(1)),
            (
                "Fails".to_owned(),
                FeedState::Failed(FeedFailure::Search(SearchError::Timeout))
            ),
            (
                "Keyed".to_owned(),
                FeedState::Failed(FeedFailure::Open(OpenError::Key(
                    crate::feeds::KeyError::Unavailable(Unavailable::Locked)
                )))
            ),
        ]
    );
    assert_eq!(keyed.queries().len(), 0);
    assert_eq!(results.found.len(), 1);
}

#[test]
fn a_cancelled_search_sends_nothing_more() {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([release("x", "Example Manga v01", 1)]);
    let cancel = Cancel::default();
    cancel.cancel();
    let mut updates = 0;
    run(
        &feeds.service,
        FeedMedia::Manga,
        "Example Manga",
        &work(&titles("Example Manga")),
        &cancel,
        |_| updates += 1,
    );
    assert_eq!(updates, 0);
    assert_eq!(a.queries().len(), 0);
}

#[test]
fn a_cancelled_search_stops_waiting_for_its_feeds() {
    let feeds = Feeds::new();
    let (_, slow) = feeds.add("Slow", PLAIN);
    slow.set_delay(std::time::Duration::from_secs(30));
    slow.put([release("x", "Example Manga v01", 1)]);
    let cancel = Cancel::default();
    let stop = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        stop.cancel();
    });
    let started = std::time::Instant::now();
    let mut updates = 0;
    run(
        &feeds.service,
        FeedMedia::Manga,
        "Example Manga",
        &work(&titles("Example Manga")),
        &cancel,
        |_| updates += 1,
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(updates, 1, "the feeds, then nothing");
    stopper.join().unwrap();
}

/// A feed that stops the search it is part of while it answers, as
/// leaving the page does while a feed is still being read.
struct Leaves {
    cancel: Cancel,
}

impl sources::Feed for Leaves {
    fn id(&self) -> &'static str {
        "leaves"
    }
    fn name(&self) -> &'static str {
        "Leaves"
    }
    fn enabled(&self) -> bool {
        true
    }
    fn search(&self, _: &Query) -> Result<sources::search::SearchResults, SearchError> {
        self.cancel.cancel();
        Err(SearchError::Timeout)
    }
    fn torrent(
        &self,
        _: &sources::link::TorrentUrl,
    ) -> Result<sources::search::TorrentFile, SearchError> {
        Err(SearchError::Status(404))
    }
}

#[test]
fn a_search_stopped_while_a_feed_answers_reports_nothing_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.toml");
    let fake = Fake::default();
    let cancel = Cancel::default();
    let stop = cancel.clone();
    let service = FeedsService::new(
        move || FeedsStore::load(path.clone()),
        move || keys(&fake),
        move |_: FeedConfig| -> Result<Arc<dyn sources::Feed>, SearchError> {
            Ok(Arc::new(Leaves {
                cancel: stop.clone(),
            }))
        },
    );
    let draft = FeedDraft {
        name: "Leaves".into(),
        kind: FeedKind::Rss,
        url: PLAIN.into(),
        categories: Vec::new(),
        enabled: true,
        media: vec![FeedMedia::Manga],
    };
    service.save(None, &draft, KeyEdit::Keep).unwrap();
    let mut updates = Vec::new();
    run(
        &service,
        FeedMedia::Manga,
        "Example Manga",
        &work(&titles("Example Manga")),
        &cancel,
        |u| updates.push(u),
    );
    assert!(
        matches!(updates.as_slice(), [Update::Feeds { .. }]),
        "the feeds, then nothing: {updates:?}"
    );
}

#[test]
fn with_no_feed_enabled_the_search_says_how_many_there_are() {
    let feeds = Feeds::new();
    let results = search(&feeds, "Example Manga");
    assert_eq!(results.feeds, Some(Vec::new()));
    assert_eq!(results.total, 0);
    assert!(!results.running());

    let (id, a) = feeds.add("Off", PLAIN);
    feeds.service.set_enabled(&id, false).unwrap();
    let results = search(&feeds, "Example Manga");
    assert_eq!(results.feeds, Some(Vec::new()));
    assert_eq!(results.total, 1);
    assert_eq!(a.queries().len(), 0);
}

#[test]
fn a_search_asks_only_the_feeds_of_its_media() {
    let feeds = Feeds::new();
    let (manga_id, manga) = feeds.add_for("Feed A", PLAIN, &[FeedMedia::Manga]);
    let (anime_id, anime) = feeds.add_for("Feed B", PLAIN, &[FeedMedia::Anime]);
    let (both_id, both) = feeds.add_for("Feed C", PLAIN, &[FeedMedia::Anime, FeedMedia::Manga]);
    for fake in [&manga, &anime, &both] {
        fake.put([release("x", "Example Manga v01", 3)]);
    }

    let results = search(&feeds, "Example Manga");
    let rows: Vec<FeedId> = results.feeds.unwrap().into_iter().map(|r| r.id).collect();
    assert_eq!(rows, [manga_id.clone(), both_id.clone()]);
    assert_eq!(results.total, 2);
    assert_eq!(
        anime.queries().len(),
        0,
        "an anime feed is not asked for manga"
    );
    assert_eq!((manga.queries().len(), both.queries().len()), (1, 1));
    assert!(results.found.iter().all(|f| f.feed != anime_id));

    // The anime filter, for "Find episodes".
    let mut results = Results::default();
    run(
        &feeds.service,
        FeedMedia::Anime,
        "Example Manga",
        &work(&titles("Example Manga")),
        &Cancel::default(),
        |u| results.apply(u),
    );
    let rows: Vec<FeedId> = results.feeds.unwrap().into_iter().map(|r| r.id).collect();
    assert_eq!(rows, [anime_id, both_id]);
    assert_eq!(
        manga.queries().len(),
        1,
        "a manga feed is not asked for anime"
    );
    assert_eq!(anime.queries().len(), 1);
}

#[test]
fn with_no_feed_of_its_media_a_search_says_there_is_none_to_turn_on() {
    let feeds = Feeds::new();
    let (_, anime) = feeds.add_for("Feed B", PLAIN, &[FeedMedia::Anime]);
    let results = search(&feeds, "Example Manga");
    assert_eq!(results.feeds, Some(Vec::new()));
    assert_eq!(
        results.total, 0,
        "an anime feed is not one to turn on for manga"
    );
    assert!(!results.running());
    assert_eq!(anime.queries().len(), 0);
}

#[test]
fn an_opener_that_panics_fails_its_feed_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feeds.toml");
    let fake = Fake::default();
    let service = FeedsService::new(
        move || FeedsStore::load(path.clone()),
        move || keys(&fake),
        |_: FeedConfig| -> Result<Arc<dyn sources::Feed>, SearchError> {
            panic!("a broken opener")
        },
    );
    let draft = FeedDraft {
        name: "Broken".into(),
        kind: FeedKind::Rss,
        url: PLAIN.into(),
        categories: Vec::new(),
        enabled: true,
        media: vec![FeedMedia::Manga],
    };
    service.save(None, &draft, KeyEdit::Keep).unwrap();
    let feeds = service.searchable(FeedMedia::Manga).feeds;
    assert!(matches!(
        feeds[0].opened,
        Err(OpenError::Search(SearchError::Failed))
    ));
}

#[test]
fn holdings_come_from_the_files_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = library(dir.path(), &["v01", "v02", "c010"]);
    let have = holdings(&store, work).unwrap();
    assert_eq!(
        have.volumes.into_iter().collect::<Vec<_>>(),
        [Number::whole(1), Number::whole(2)]
    );
    assert_eq!(
        have.chapters.into_iter().collect::<Vec<_>>(),
        [Number::whole(10)]
    );
}

/// Links `work` to the entry `remote` of the tracker "fake".
pub(crate) fn link(store: &Store, work: WorkId, remote: &str) {
    store
        .set_link(domain::tracker::TrackerLink {
            work,
            tracker: TrackerKey::new("fake").unwrap(),
            remote_id: RemoteId::new(remote).unwrap(),
            status: None,
            score: None,
            remote_progress: None,
            synced_at: None,
        })
        .unwrap();
}

#[test]
fn a_tracker_entry_has_what_its_linked_works_have() {
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = library(dir.path(), &["v01", "v02"]);
    let tracker = TrackerKey::new("fake").unwrap();
    let remote = RemoteId::new("6").unwrap();
    // Not linked yet: a page of the entry knows nothing on disk.
    let none = holdings_of(&store, None, Some((&tracker, &remote))).unwrap();
    assert_eq!(none, Holdings::default());

    link(&store, work, "6");
    let have = holdings_of(&store, None, Some((&tracker, &remote))).unwrap();
    assert_eq!(
        have.volumes.iter().copied().collect::<Vec<_>>(),
        [Number::whole(1), Number::whole(2)]
    );
    // The work named and linked counts once.
    assert_eq!(
        holdings_of(&store, Some(work), Some((&tracker, &remote))).unwrap(),
        have
    );
    // Another entry's works are not this one's.
    let other = RemoteId::new("7").unwrap();
    assert_eq!(
        holdings_of(&store, None, Some((&tracker, &other))).unwrap(),
        Holdings::default()
    );
}

#[test]
fn two_folders_of_one_entry_add_up() {
    let dir = tempfile::tempdir().unwrap();
    let (store, first) = library(dir.path(), &["v01"]);
    let second = add_work(&store, &dir.path().join("second"), &["v03", "c020"]);
    link(&store, first, "6");
    link(&store, second, "6");
    let tracker = TrackerKey::new("fake").unwrap();
    let remote = RemoteId::new("6").unwrap();
    let have = holdings_of(&store, Some(first), Some((&tracker, &remote))).unwrap();
    assert_eq!(
        have.volumes.into_iter().collect::<Vec<_>>(),
        [Number::whole(1), Number::whole(3)]
    );
    assert_eq!(
        have.chapters.into_iter().collect::<Vec<_>>(),
        [Number::whole(20)]
    );
    // Without a tracker entry, only the work named.
    let own = holdings_of(&store, Some(first), None).unwrap();
    assert_eq!(
        own.volumes.into_iter().collect::<Vec<_>>(),
        [Number::whole(1)]
    );
    assert!(own.chapters.is_empty());
}

#[test]
fn a_group_names_its_releases_past_the_hidden_ones() {
    let feeds = Feeds::new();
    let (_, a) = feeds.add("Feed A", PLAIN);
    a.put([
        release("x", "Example Manga Gaiden v01", 1),
        release(
            "x",
            "Example Manga Another Entirely Different Long Story v09",
            2,
        ),
        release("x", "Example Manga v01", 3),
        release("x", "Example Manga v01 (Digital)", 30),
    ]);
    let results = search(&feeds, "Example Manga");
    let titles = |g: &Group| -> Vec<String> {
        g.items
            .iter()
            .map(|&i| results.found[i].release.item.title.clone())
            .collect()
    };
    let groups = results.groups(false, &Holdings::default());
    assert_eq!(groups.len(), 1);
    let mut shown = titles(&groups[0]);
    shown.sort();
    assert_eq!(shown, ["Example Manga v01", "Example Manga v01 (Digital)"]);
    let with_weak = results.groups(true, &Holdings::default());
    let all: Vec<String> = with_weak.iter().flat_map(titles).collect();
    assert!(all.contains(&"Example Manga Gaiden v01".to_owned()));
    assert!(
        !all.iter().any(|t| t.contains("Another")),
        "dropped: {all:?}"
    );
}

#[test]
fn a_part_chapter_on_disk_keeps_its_part() {
    assert_eq!(
        number(domain::library::Number::from_thousandths(10_500)),
        Number {
            whole: 10,
            thousandths: 500
        }
    );
    assert_eq!(
        number(domain::library::Number::from_thousandths(7_000)),
        Number::whole(7)
    );
}

#[test]
fn sizes_read_as_people_write_them() {
    assert_eq!(size_text(312_000_000), "312 MB");
    assert_eq!(size_text(2_600_000_000), "2.6 GB");
    assert_eq!(size_text(4_000), "4 KB");
    assert_eq!(size_text(12), "12 B");
}

/// A library in `dir` with one manga, "Example Manga", whose files are
/// named by `files`: `v01` is volume 1, `c010` chapter 10.
pub(crate) fn library(dir: &std::path::Path, files: &[&str]) -> (Store, WorkId) {
    let store = Store::open(dir.join("db.sqlite3")).unwrap();
    let work = add_work(&store, &dir.join("library"), files);
    (store, work)
}

/// Adds the library folder `folder` to `store`, with one manga, "Example
/// Manga", whose files are named as [`library`] names them; returns it.
pub(crate) fn add_work(store: &Store, folder: &std::path::Path, files: &[&str]) -> WorkId {
    use domain::{
        library::{
            ChapterFile, ContentHash, Number as Num, ScannedChapter, ScannedLibrary, ScannedWork,
        },
        time::Timestamp,
    };
    let before = store.works(None).unwrap().len();
    let chapters = files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let n: u32 = f[1..].parse().unwrap();
            let mut hash = [0u8; 32];
            hash[0] = u8::try_from(i + 1).unwrap();
            hash[1] = u8::try_from(before + 1).unwrap();
            ScannedChapter {
                volume: f.starts_with('v').then(|| Num::whole(n)).flatten(),
                number: f.starts_with('c').then(|| Num::whole(n)).flatten(),
                title: None,
                file: ChapterFile {
                    path: format!("Example Manga/{f}.cbz").into(),
                    size: 10,
                    modified: Timestamp::from_millis(1),
                    hash: ContentHash::from_bytes(hash),
                },
                video: None,
            }
        })
        .collect();
    store
        .upsert_library(
            ScannedLibrary {
                folder: folder.to_owned(),
                works: vec![ScannedWork {
                    path: "Example Manga".into(),
                    title: "Example Manga".into(),
                    kind: MediaKind::Manga,
                    chapters,
                }],
            },
            Timestamp::from_millis(1),
        )
        .unwrap();
    let works = store.works(None).unwrap();
    assert_eq!(works.len(), before + 1, "one work more");
    works.into_iter().map(|w| w.id).max().unwrap()
}
