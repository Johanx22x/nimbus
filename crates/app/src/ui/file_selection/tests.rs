// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The file selection over the in-memory engine and fake feeds, with
//! fictional torrents; nothing touches the network.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use domain::magnet::Magnet;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, size};
use sources::{
    fake::{release, torrent_release},
    search::TorrentFile,
};
use storage::Store;
use torrent::{Engine, NetworkSettings, fake::FakeEngine};

use super::*;
use crate::{
    feeds::find::{
        self,
        tests::{Feeds, PLAIN},
    },
    services::downloads::{Launch, Notify, Setup, tests::torrent_bytes},
    settings::SettingsStore,
};

/// Starts a new in-memory engine each time, with `swarm` reachable by
/// magnet link.
#[derive(Default)]
struct Launcher {
    swarm: Mutex<Vec<Metainfo>>,
    launches: AtomicUsize,
}

impl Launch for Launcher {
    fn launch(
        &self,
        _: &torrent::Roots,
        network: &NetworkSettings,
    ) -> Result<Arc<dyn Engine>, EngineError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let engine = FakeEngine::new();
        engine.set_network(network.clone())?;
        for m in self.swarm.lock().unwrap().iter() {
            engine.publish(m.clone());
        }
        Ok(Arc::new(engine))
    }
}

/// A download service on a new database and engine root, with DHT on so
/// a magnet link has somewhere to ask.
struct Downloads {
    dir: tempfile::TempDir,
    store: Store,
    launcher: Arc<Launcher>,
    service: Arc<DownloadService>,
}

impl Downloads {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("library.sqlite3")).unwrap();
        let root = dir.path().join("Manga").join(".engine");
        let launcher = Arc::new(Launcher::default());
        let notify: Notify = Arc::new(|_| {});
        let mut setup = Setup::new(store.clone(), root, notify);
        setup.launcher = Arc::clone(&launcher) as Arc<dyn Launch>;
        setup.network.dht = true;
        let service = DownloadService::new(setup);
        Self {
            dir,
            store,
            launcher,
            service,
        }
    }

    fn folder(&self) -> PathBuf {
        self.dir.path().join("Manga")
    }

    /// Makes `m` reachable by its magnet link.
    fn publish(&self, m: &Metainfo) {
        self.launcher.swarm.lock().unwrap().push(m.clone());
    }
}

fn torrent(files: &[(&str, usize)], seed: u8) -> Metainfo {
    Metainfo::from_torrent(&torrent_bytes("Example Manga", files, seed)).unwrap()
}

/// The usual torrent: two volumes, one the reader cannot open, a note.
fn volumes(seed: u8) -> Metainfo {
    torrent(
        &[
            ("Example Manga v01.cbz", 1000),
            ("Example Manga v02.cbz", 2000),
            ("Example Manga v03.cbr", 3000),
            ("notes.txt", 10),
        ],
        seed,
    )
}

fn magnet_of(m: &Metainfo) -> ReleaseLink {
    ReleaseLink::Magnet(
        Magnet::parse(&format!("magnet:?xt=urn:btih:{}", m.info_hashes.primary())).unwrap(),
    )
}

/// The pick of `m` by its magnet link, from `feed`.
fn magnet_pick(feed: &crate::feeds::FeedId, m: &Metainfo) -> Picked {
    let mut r = release(feed.as_str(), "Example Manga v01-03", 1);
    r.link = magnet_of(m);
    Picked {
        feed: feed.clone(),
        link: r.link.clone(),
        release: r,
    }
}

fn have(volumes: &[u32]) -> Holdings {
    Holdings {
        volumes: volumes
            .iter()
            .map(|&v| parser::manga::Number::whole(v))
            .collect(),
        chapters: std::collections::BTreeSet::default(),
    }
}

/// Plenty of room.
#[expect(clippy::unnecessary_wraps, reason = "the backend's reader type")]
fn roomy(_: &Path) -> Option<u64> {
    Some(100 << 30)
}

/// Room for the margin and a few bytes more.
#[expect(clippy::unnecessary_wraps, reason = "the backend's reader type")]
fn tight(_: &Path) -> Option<u64> {
    Some(FREE_SPACE_MARGIN + 1500)
}

/// The dialog over a window, as the root shows it.
struct Host {
    view: Entity<FileSelection>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        crate::ui::with_focus_keys(div())
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p(theme.layout.page_pad.0)
            .child(self.view.clone())
    }
}

struct Dialog<'a> {
    view: Entity<FileSelection>,
    events: Rc<RefCell<Vec<FilesEvent>>>,
    cx: &'a mut VisualTestContext,
}

fn globals(cx: &mut TestAppContext, notice_seen: bool) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
        Prefs::update(cx, |s| s.download_notice_seen = notice_seen);
    });
}

/// The dialog for `open` on `backend`, the window 1280 × 900.
fn open(open: OpenFiles, backend: Backend, cx: &mut TestAppContext) -> Dialog<'_> {
    let events: Rc<RefCell<Vec<FilesEvent>>> = Rc::default();
    let seen = events.clone();
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| FileSelection::new(open, backend, window, cx));
        cx.subscribe(&view, move |_, _, e: &FilesEvent, _| {
            seen.borrow_mut().push(e.clone());
        })
        .detach();
        Host { view }
    });
    cx.simulate_resize(size(px(1280.0), px(900.0)));
    let view = host.read_with(cx, |h, _| h.view.clone());
    Dialog { view, events, cx }
}

fn backend(feeds: &Feeds, downloads: &Downloads, free_space: fn(&Path) -> Option<u64>) -> Backend {
    Backend {
        feeds: feeds.service.clone(),
        downloads: Some(Arc::clone(&downloads.service)),
        folder: Some(downloads.folder()),
        free_space,
        repacks: || false,
    }
}

fn leak(selector: &str) -> &'static str {
    Box::leak(selector.to_owned().into_boxed_str())
}

impl Dialog<'_> {
    /// Runs until `done` holds: the dialog's calls run on threads of
    /// their own.
    fn settle(&mut self, what: &str, done: impl Fn(&FileSelection) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.cx.run_until_parked();
            if self.view.read_with(self.cx, |v, _| done(v)) {
                return;
            }
            assert!(Instant::now() < deadline, "never {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn choosing(&mut self) {
        self.settle("listed the files", |v| *v.step() == Step::Choosing);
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

    fn chosen(&mut self) -> Vec<bool> {
        self.view.read_with(self.cx, |v, _| {
            let c = v.choice().unwrap();
            (0..c.entries().len()).map(|i| c.is_chosen(i)).collect()
        })
    }

    fn starts(&mut self) -> usize {
        self.view.read_with(self.cx, |v, _| v.starts())
    }

    fn text(&mut self, selector: &str) -> bool {
        self.drawn(selector)
    }
}

#[gpui::test]
fn a_magnet_is_read_then_the_chosen_files_start_once(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(1);
    downloads.publish(&m);
    let request = OpenFiles {
        picked: magnet_pick(&feed, &m),
        have: have(&[1]),
        work: Some(tracker::sync::WorkKey {
            kind: tracker::MediaKind::Manga,
            id: tracker::RemoteId(7),
        }),
        local: None,
        title: Some("Example Manga".to_owned()),
    };
    let mut d = open(request, backend(&feeds, &downloads, roomy), cx);
    d.choosing();
    // Focus is on the first file, for the keyboard.
    let first = d.cx.update(|window, cx| d.view.read(cx).focused(window));
    assert_eq!(first, Some(0));
    assert!(d.drawn("files-row-0") && d.drawn("files-row-3"));
    // v01 is on disk, v03 and the note cannot be read: only v02 starts
    // chosen.
    assert_eq!(d.chosen(), [false, true, false, false]);
    assert!(d.drawn("files-badge-0"), "on disk");
    assert!(d.drawn("files-badge-2"), "not readable");
    assert!(!d.drawn("files-badge-1"));
    assert!(d.drawn("files-free") && d.drawn("files-summary"));

    // The user takes v01 as well; the unreadable one does not move.
    d.click("files-row-0");
    d.click("files-row-2");
    assert_eq!(d.chosen(), [true, true, false, false]);

    // A second press while it starts does nothing, nor one after.
    d.view.update_in(d.cx, |v, window, cx| {
        v.download(window, cx);
        v.download(window, cx);
    });
    d.settle("started", |v| v.started);
    d.click("files-download");
    assert_eq!(d.starts(), 1);
    let events = d.events.borrow().clone();
    let [FilesEvent::Started(id)] = events.as_slice() else {
        panic!("one start: {events:?}");
    };
    let rows = downloads.service.rows();
    assert_eq!(rows.len(), 1);
    let stored = &rows[0].download;
    assert_eq!(stored.id, *id);
    assert_eq!(stored.feed.as_deref(), Some(feed.as_str()));
    assert_eq!(stored.release_title, "Example Manga v01-03");
    assert_eq!(stored.selected_bytes, 3000);
    let files = downloads.store.download_files(*id).unwrap();
    assert_eq!(
        files.iter().map(|f| f.selected).collect::<Vec<_>>(),
        [true, true, false, false]
    );
}

#[gpui::test]
fn cancel_during_the_wait_closes_and_ends_it(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    // Never published: the metadata would never come. The service's own
    // tests cancel a wait under way, on a thread; here Cancel is pressed
    // before the read runs.
    let m = volumes(2);
    let backend = backend(&feeds, &downloads, roomy);
    let events: Rc<RefCell<Vec<FilesEvent>>> = Rc::default();
    let (host, cx) = cx.add_window_view(|_, _| Empty);
    let seen = events.clone();
    let view = cx.update(|window, cx| {
        let view = cx.new(|cx| {
            FileSelection::new(
                OpenFiles {
                    picked: magnet_pick(&feed, &m),
                    have: Holdings::default(),
                    work: None,
                    local: None,
                    title: Some("Example Manga".to_owned()),
                },
                backend,
                window,
                cx,
            )
        });
        cx.subscribe(&view, move |_, e: &FilesEvent, _| {
            seen.borrow_mut().push(e.clone());
        })
        .detach();
        assert_eq!(*view.read(cx).step(), Step::Reading);
        view.update(cx, FileSelection::close);
        view
    });
    cx.run_until_parked();
    drop(host);
    assert_eq!(events.borrow().as_slice(), [FilesEvent::Close]);
    assert_eq!(view.read_with(cx, |v, _| v.step().clone()), Step::Reading);
    assert_eq!(
        downloads.launcher.launches.load(Ordering::SeqCst),
        0,
        "the wait never began"
    );
    assert_eq!(downloads.service.rows().len(), 0);
}

#[gpui::test]
fn a_magnet_with_nowhere_to_ask_is_said_in_our_words(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    downloads
        .service
        .set_network(NetworkSettings::default())
        .unwrap();
    let m = volumes(12);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.settle("failed", |v| matches!(v.step(), Step::Failed(_)));
    let Step::Failed(why) = d.view.read_with(d.cx, |v, _| v.step().clone()) else {
        unreachable!()
    };
    assert_eq!(why, d.cx.update(|_, cx| cx.t("download-error-no-peers")));
    assert!(!downloads.service.engine_running());
}

/// An empty window.
struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn the_library_decides_what_starts_chosen(cx: &mut TestAppContext) {
    globals(cx, true);
    let dir = tempfile::tempdir().unwrap();
    let (store, work) = crate::feeds::find::tests::library(dir.path(), &["v01", "v02"]);
    let have = find::holdings_of(&store, Some(work), None).unwrap();
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = torrent(
        &[
            ("Example Manga v01.cbz", 10),
            ("Example Manga v02.cbz", 10),
            ("Example Manga v03.cbz", 10),
            ("Example Manga v04/001.jpg", 10),
            ("Example Manga v04/002.jpg", 10),
        ],
        3,
    );
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have,
            work: None,
            local: Some(work),
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    assert_eq!(d.chosen(), [false, false, true, true]);
    let files = d.view.read_with(d.cx, |v, _| v.choice().unwrap().files());
    assert_eq!(files, [2, 3, 4], "a folder of pages comes whole");
}

#[gpui::test]
fn the_parts_of_a_magnet_link_left_out_are_counted_in_one_line(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(2);
    downloads.publish(&m);
    // A web seed and a peer address: both left out by the magnet rules.
    let link = format!(
        "magnet:?xt=urn:btih:{}&ws=https%3A%2F%2Fseed.example.test%2Ff&x.pe=203.0.113.5%3A6881",
        m.info_hashes.primary()
    );
    let magnet = Magnet::parse(&link).unwrap();
    assert_eq!(magnet.dropped(), 2);
    let mut picked = magnet_pick(&feed, &m);
    picked.link = ReleaseLink::Magnet(magnet);
    picked.release.link = picked.link.clone();
    let mut d = open(
        OpenFiles {
            picked,
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    assert!(d.drawn("files-ignored"));
    let said = d.cx.update(|_, cx| {
        let mut a = FluentArgs::new();
        a.set("count", 2);
        cx.t_args("files-ignored", &a)
    });
    assert!(said.contains("2 parts"), "{said}");
    assert_eq!(d.view.read_with(d.cx, |v, _| v.ignored_parts()), 2);
}

#[gpui::test]
fn a_whole_magnet_link_says_nothing_of_parts(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(2);
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    assert!(!d.drawn("files-ignored"));
}

#[gpui::test]
fn a_rar_file_is_chosen_when_it_can_be_repacked(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(9);
    downloads.publish(&m);
    let mut repacking = backend(&feeds, &downloads, roomy);
    repacking.repacks = || true;
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        repacking,
        cx,
    );
    d.choosing();
    assert_eq!(d.chosen(), [true, true, true, false]);
    let size = d.view.read_with(d.cx, |v, _| v.choice().unwrap().bytes());
    assert_eq!(size, 6000, "the archive's own size");
}

#[gpui::test]
fn unreadable_files_cannot_be_chosen_even_by_select_all(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(4);
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    d.click("files-none");
    assert_eq!(d.chosen(), [false; 4]);
    // Nothing chosen: "Download" does nothing.
    d.click("files-download");
    assert_eq!(d.starts(), 0);
    d.click("files-all");
    assert_eq!(d.chosen(), [true, true, false, false]);
    d.click("files-row-3");
    assert_eq!(d.chosen(), [true, true, false, false]);
}

#[gpui::test]
fn too_little_room_is_said_inline_and_blocks_the_start(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(5);
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, tight),
        cx,
    );
    d.choosing();
    // v01 and v02, 3000 bytes, with room for 1500 past the margin.
    assert!(d.drawn("files-problem"));
    let text = d.cx.update(|_, cx| {
        DownloadError::NoSpace {
            needed: 3000,
            available: FREE_SPACE_MARGIN + 1500,
        }
        .message(cx.global::<I18n>())
    });
    assert!(text.starts_with("Not enough free space"), "{text}");
    d.click("files-download");
    assert_eq!(d.starts(), 0);
    // Leaving v02 out makes it fit.
    d.click("files-row-1");
    assert!(!d.drawn("files-problem"));
    d.click("files-download");
    d.settle("started", |v| v.starts() == 1 && !v.starting);
    assert_eq!(downloads.service.rows().len(), 1);
}

#[gpui::test]
fn the_first_download_shows_the_notice_once(cx: &mut TestAppContext) {
    globals(cx, false);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let (first, second) = (volumes(6), volumes(7));
    downloads.publish(&first);
    downloads.publish(&second);
    let request = |m: &Metainfo| OpenFiles {
        picked: magnet_pick(&feed, m),
        have: Holdings::default(),
        work: None,
        local: None,
        title: Some("Example Manga".to_owned()),
    };
    let backend = backend(&feeds, &downloads, roomy);
    let mut d = open(request(&first), backend.clone(), cx);
    d.choosing();
    d.click("files-download");
    assert_eq!(
        d.view.read_with(d.cx, |v, _| v.step().clone()),
        Step::Notice
    );
    assert!(d.text("files-notice-0") && d.text("files-notice-1") && d.text("files-notice-2"));
    assert_eq!(
        d.starts(),
        0,
        "nothing starts before the notice is answered"
    );
    // Escape goes back to the files, the notice still unanswered.
    d.cx.simulate_keystrokes("escape");
    d.cx.run_until_parked();
    assert_eq!(
        d.view.read_with(d.cx, |v, _| v.step().clone()),
        Step::Choosing
    );
    assert!(d.events.borrow().is_empty());
    assert!(
        !d.cx
            .update(|_, cx| Prefs::settings(cx).download_notice_seen)
    );
    // Focus is back on Download: Enter brings the notice again.
    d.cx.simulate_keystrokes("enter");
    d.cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    d.cx.run_until_parked();
    assert_eq!(
        d.view.read_with(d.cx, |v, _| v.step().clone()),
        Step::Notice,
        "focus went back to Download"
    );
    d.cx.simulate_keystrokes("escape");
    d.cx.run_until_parked();

    d.click("files-download");
    d.click("files-continue");
    d.settle("started", |v| v.starts() == 1 && !v.starting);
    assert!(d.cx.update(|_, cx| Prefs::settings(cx).download_notice_seen));
    assert!(matches!(
        d.events.borrow().as_slice(),
        [FilesEvent::Started(_)]
    ));

    // The next download starts straight away.
    let view = d.cx.update(|window, cx| {
        cx.new(|cx| FileSelection::new(request(&second), backend, window, cx))
    });
    let mut again = Dialog {
        view,
        events: Rc::default(),
        cx: d.cx,
    };
    again.choosing();
    again.view.update_in(again.cx, FileSelection::download);
    again.settle("started", |v| v.starts() == 1 && !v.starting);
    assert_ne!(
        again.view.read_with(again.cx, |v, _| v.step().clone()),
        Step::Notice
    );
    assert_eq!(downloads.service.rows().len(), 2);
}

#[gpui::test]
fn the_notice_leads_to_the_network_settings(cx: &mut TestAppContext) {
    globals(cx, false);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(8);
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    d.click("files-download");
    d.click("files-network");
    assert_eq!(d.events.borrow().as_slice(), [FilesEvent::NetworkSettings]);
    assert!(d.cx.update(|_, cx| Prefs::settings(cx).download_notice_seen));
    assert_eq!(d.starts(), 0);
}

#[gpui::test]
fn the_notice_says_the_seeding_limits_and_the_folder(cx: &mut TestAppContext) {
    globals(cx, false);
    cx.update(|cx| {
        let both = seeding_text(SeedLimits::DEFAULT, cx);
        assert_eq!(
            both,
            "Each download is shared until a ratio of 1.0 or 72 hours, whichever comes first."
        );
        assert_eq!(
            seeding_text(SeedLimits::NONE, cx),
            "Downloads are not shared once they are complete."
        );
        assert_eq!(
            seeding_text(SeedLimits::UNLIMITED, cx),
            "Each download is shared until you stop it."
        );
        let ratio = SeedLimits {
            ratio: Some(torrent::Ratio::from_hundredths(125)),
            time: None,
        };
        assert_eq!(
            seeding_text(ratio, cx),
            "Each download is shared until a ratio of 1.25."
        );
    });
    assert_eq!(ratio_text(150), "1.5");
    assert_eq!(ratio_text(200), "2.0");
}

#[gpui::test]
fn a_torrent_file_comes_through_its_own_feed(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, fake) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let bytes = torrent_bytes("Example Manga", &[("Example Manga v09.cbz", 100)], 9);
    let url = "https://feed.example.test/get/9.torrent";
    fake.put_torrent(url, TorrentFile::Bytes(bytes));
    let r = torrent_release(feed.as_str(), "Example Manga v09", url);
    let picked = Picked {
        feed: feed.clone(),
        link: r.link.clone(),
        release: r,
    };
    let mut d = open(
        OpenFiles {
            picked,
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    assert_eq!(d.chosen(), [true]);
    assert_eq!(
        downloads.launcher.launches.load(Ordering::SeqCst),
        0,
        "a file needs no engine to be read"
    );
}

#[gpui::test]
fn a_feed_that_is_gone_or_a_missing_library_is_said(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let r = torrent_release(
        feed.as_str(),
        "Example Manga v09",
        "https://feed.example.test/x",
    );
    let picked = Picked {
        feed: feed.clone(),
        link: r.link.clone(),
        release: r,
    };
    feeds.service.delete(&feed).unwrap();
    let request = OpenFiles {
        picked,
        have: Holdings::default(),
        work: None,
        local: None,
        title: Some("Example Manga".to_owned()),
    };
    let mut d = open(request.clone(), backend(&feeds, &downloads, roomy), cx);
    d.settle("failed", |v| matches!(v.step(), Step::Failed(_)));
    let Step::Failed(why) = d.view.read_with(d.cx, |v, _| v.step().clone()) else {
        unreachable!()
    };
    assert_eq!(why, d.cx.update(|_, cx| cx.t("download-error-feed-gone")));
    assert!(d.drawn("files-failed"));
    d.click("files-back");
    assert_eq!(d.events.borrow().as_slice(), [FilesEvent::Close]);

    // No library database: no download service.
    let mut none = backend(&feeds, &downloads, roomy);
    none.downloads = None;
    let view =
        d.cx.update(|window, cx| cx.new(|cx| FileSelection::new(request, none, window, cx)));
    let mut d = Dialog {
        view,
        events: Rc::default(),
        cx: d.cx,
    };
    d.settle("failed", |v| matches!(v.step(), Step::Failed(_)));
    let Step::Failed(why) = d.view.read_with(d.cx, |v, _| v.step().clone()) else {
        unreachable!()
    };
    assert_eq!(why, d.cx.update(|_, cx| cx.t("files-unavailable")));
}

#[gpui::test]
fn thousands_of_files_draw_only_the_rows_in_view(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let names: Vec<String> = (0..5000)
        .map(|i| format!("Example Manga c{i:04}.cbz"))
        .collect();
    let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    let m = torrent(&files, 10);
    downloads.publish(&m);
    let started = Instant::now();
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    let drawn = d.view.read_with(d.cx, |v, _| v.rows_drawn());
    assert!(drawn > 0 && drawn < 100, "{drawn} rows drawn");
    assert!(d.drawn("files-row-0") && !d.drawn("files-row-4999"));
    d.click("files-none");
    d.click("files-all");
    let count = d.view.read_with(d.cx, |v, _| v.choice().unwrap().count());
    assert_eq!(count, 5000);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    // Tab walks the rows past the ones in view, the list following.
    let rows = d.view.read_with(d.cx, |v, _| v.readable_rows().len());
    assert_eq!(rows, 5000);
    assert!(!d.drawn("files-row-30"));
    d.click("files-row-0");
    for _ in 0..30 {
        d.cx.simulate_keystrokes("tab");
    }
    d.cx.run_until_parked();
    assert!(
        d.drawn("files-row-30"),
        "the list scrolled to the focused row"
    );
    let at = d.cx.update(|window, cx| d.view.read(cx).focused(window));
    assert_eq!(at, Some(30));
}

#[gpui::test]
fn a_listed_torrent_draws_no_frame_while_idle(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(11);
    downloads.publish(&m);
    let mut d = open(
        OpenFiles {
            picked: magnet_pick(&feed, &m),
            have: Holdings::default(),
            work: None,
            local: None,
            title: Some("Example Manga".to_owned()),
        },
        backend(&feeds, &downloads, roomy),
        cx,
    );
    d.choosing();
    d.cx.run_until_parked();
    let before = d.view.read_with(d.cx, |v, _| v.frames());
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(10));
        d.cx.run_until_parked();
    }
    assert_eq!(d.view.read_with(d.cx, |v, _| v.frames()), before);
}

#[gpui::test]
fn the_dialog_is_centred_and_fits_from_360_to_2560(cx: &mut TestAppContext) {
    globals(cx, true);
    let feeds = Feeds::new();
    let (feed, _) = feeds.add("Feed A", PLAIN);
    let downloads = Downloads::new();
    let m = volumes(40);
    downloads.publish(&m);
    let request = OpenFiles {
        picked: magnet_pick(&feed, &m),
        have: Holdings::default(),
        work: None,
        local: None,
        title: Some("Example Manga".to_owned()),
    };
    let mut d = open(request, backend(&feeds, &downloads, roomy), cx);
    d.choosing();
    for (w, h) in [(360.0, 640.0), (1280.0, 900.0), (2560.0, 1440.0)] {
        d.cx.simulate_resize(size(px(w), px(h)));
        d.cx.run_until_parked();
        let dialog = d.cx.debug_bounds("file-selection").expect("the dialog");
        assert!(dialog.size.width <= px(DIALOG_MAX), "{w}: {dialog:?}");
        assert!(dialog.size.width < px(w), "{w}: room on the sides");
        let (cx_, cy) = (dialog.center().x, dialog.center().y);
        assert!((cx_ - px(w / 2.0)).abs() < px(1.0), "{w}: centred across");
        assert!((cy - px(h / 2.0)).abs() < px(1.0), "{w}: centred down");
        // Four rows, a toolbar and a footer: it does not stretch to the
        // window's height.
        assert!(dialog.size.height < px(560.0), "{w}: {dialog:?}");
        for part in [
            "files-row-0",
            "files-row-3",
            "files-download",
            "files-summary",
        ] {
            let at = d.cx.debug_bounds(part).expect(part);
            assert!(
                at.left() >= dialog.left() && at.right() <= dialog.right(),
                "{w}: {part} inside the dialog"
            );
        }
    }
}
