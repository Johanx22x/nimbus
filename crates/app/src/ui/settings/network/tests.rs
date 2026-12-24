// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Network and downloads on the in-memory engine: values go
//! to `settings.toml` and to the engine, once per change. No network, no
//! real window.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, FocusHandle, Modifiers, Render, TestAppContext, VisualTestContext,
    Window, size,
};
use torrent::{Engine as _, NetworkSettings, fake::FakeEngine};

use super::*;
use crate::{
    account::Account,
    feeds::FeedsService,
    i18n::I18n,
    links::LinkInbox,
    settings::SettingsStore,
    ui::{
        feeds::FeedsView,
        focus_key_bindings,
        folders::FoldersView,
        login::LoginView,
        settings::{Section, SettingsView},
        with_focus_keys,
    },
};

/// The download service's part, on the in-memory engine.
struct FakeControl {
    engine: FakeEngine,
    calls: Mutex<Vec<NetworkSettings>>,
    root: Mutex<PathBuf>,
    anime_root: Mutex<Option<PathBuf>>,
    cache_root: Option<PathBuf>,
    in_use: Mutex<bool>,
    /// The engine refuses every change.
    refuse: Mutex<bool>,
}

impl NetworkControl for FakeControl {
    fn network(&self) -> NetworkSettings {
        self.engine.network()
    }

    fn set_network(&self, settings: NetworkSettings) -> Result<(), DownloadError> {
        self.calls.lock().unwrap().push(settings.clone());
        if *self.refuse.lock().unwrap() {
            return Err(DownloadError::Engine(torrent::EngineError::Cancelled));
        }
        Ok(self.engine.set_network(settings)?)
    }

    fn engine_root(&self) -> PathBuf {
        self.root.lock().unwrap().clone()
    }

    fn set_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        if *self.in_use.lock().unwrap() {
            return Err(DownloadError::RootInUse);
        }
        *self.root.lock().unwrap() = root;
        Ok(())
    }

    fn anime_engine_root(&self) -> Option<PathBuf> {
        self.anime_root.lock().unwrap().clone()
    }

    fn set_anime_engine_root(&self, root: PathBuf) -> Result<(), DownloadError> {
        if *self.in_use.lock().unwrap() {
            return Err(DownloadError::RootInUse);
        }
        *self.anime_root.lock().unwrap() = Some(root);
        Ok(())
    }

    fn cache_root(&self) -> Option<PathBuf> {
        self.cache_root.clone()
    }
}

/// The window's root, as the app's: it holds focus when no control
/// does, and takes Tab.
struct Host {
    settings: Entity<SettingsView>,
    focus: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        with_focus_keys(div().track_focus(&self.focus))
            .size_full()
            .child(self.settings.clone())
    }
}

struct Screen<'a> {
    network: Entity<NetworkView>,
    control: Arc<FakeControl>,
    dir: tempfile::TempDir,
    cx: &'a mut VisualTestContext,
}

fn open(cx: &mut TestAppContext) -> Screen<'_> {
    open_saved(cx, None)
}

/// The section over a `settings.toml` that holds `saved`, if given.
fn open_saved<'a>(cx: &'a mut TestAppContext, saved: Option<&str>) -> Screen<'a> {
    let dir = tempfile::tempdir().unwrap();
    if let Some(saved) = saved {
        std::fs::write(dir.path().join("settings.toml"), saved).unwrap();
    }
    let store = SettingsStore::load(dir.path().join("settings.toml"));
    cx.update(|cx| {
        cx.set_global(Prefs::new(store));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(focus_key_bindings());
    });
    let control = Arc::new(FakeControl {
        engine: FakeEngine::new(),
        calls: Mutex::new(Vec::new()),
        root: Mutex::new(dir.path().join("Manga").join(".engine")),
        anime_root: Mutex::new(Some(dir.path().join("Anime").join(".engine"))),
        cache_root: Some(dir.path().join("cache").join("stream")),
        in_use: Mutex::new(false),
        refuse: Mutex::new(false),
    });
    let services = cx.new(|_| Services::detached());
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account, services.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let feeds = cx.new(|cx| FeedsView::new(FeedsService::detached(), cx));
        let settings = cx.new(|cx| SettingsView::new(services, login, folders, feeds, cx));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Host { settings, focus }
    });
    cx.simulate_resize(size(px(1280.0), px(900.0)));
    let settings = host.read_with(cx, |h, _| h.settings.clone());
    settings.update(cx, |s, cx| s.show(Section::Network, cx));
    let network = settings.read_with(cx, |s, _| s.network().clone());
    let fake = Arc::clone(&control);
    network.update(cx, |n, _| {
        n.set_control(fake);
        // The test's folders live in the system's temporary folder.
        n.set_volatile(Volatile::none());
    });
    cx.run_until_parked();
    Screen {
        network,
        control,
        dir,
        cx,
    }
}

impl Screen<'_> {
    fn drawn(&mut self, selector: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        self.cx
            .debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
    }

    fn click(&mut self, selector: &str) {
        let at = self
            .drawn(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx.simulate_click(at.center(), Modifiers::none());
        self.cx.run_until_parked();
    }

    fn tab(&mut self, tab: Tab) {
        self.network.update(self.cx, |n, cx| n.show(tab, cx));
        self.cx.run_until_parked();
    }

    /// Types `text` into a field one character at a time, `gap` apart.
    fn type_in(&mut self, which: Number, text: &str, gap: Duration) {
        let field = self
            .network
            .read_with(self.cx, |n, _| n.field(which).clone());
        field.update(self.cx, TextField::clear);
        for c in text.chars() {
            self.cx.executor().advance_clock(gap);
            field.update(self.cx, |f, cx| f.insert(&c.to_string(), cx));
            self.cx.run_until_parked();
        }
    }

    fn text(&mut self, which: Number) -> String {
        let field = self
            .network
            .read_with(self.cx, |n, _| n.field(which).clone());
        field.read_with(self.cx, |f, _| f.text().to_owned())
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(DEBOUNCE * 2);
        self.cx.run_until_parked();
    }

    fn calls(&self) -> usize {
        self.control.calls.lock().unwrap().len()
    }

    fn prefs(&mut self) -> NetworkPrefs {
        self.cx.update(|_, cx| Prefs::settings(cx).network)
    }

    /// What `settings.toml` holds now.
    fn saved(&self) -> crate::settings::Settings {
        SettingsStore::load(self.dir.path().join("settings.toml"))
            .get()
            .clone()
    }

    fn error(&mut self, which: Number) -> Option<&'static str> {
        self.network.read_with(self.cx, |n, _| n.error(which))
    }

    /// The text of the line under the ports, marks of direction left out.
    fn ports_line(&mut self) -> Option<String> {
        let prefs = self.prefs();
        self.network.read_with(self.cx, |n, cx| {
            n.ports_line(&prefs, cx)
                .map(|(_, text, _)| text.replace(['\u{2068}', '\u{2069}'], ""))
        })
    }
}

#[gpui::test]
fn the_defaults_are_the_engines_own(cx: &mut TestAppContext) {
    let mut s = open(cx);
    assert_eq!(
        s.prefs().engine_settings(),
        NetworkSettings::default(),
        "listening, UPnP, DHT and LAN peers off; trackers on; no caps"
    );
    assert_eq!(s.text(Number::Ratio), "1");
    assert_eq!(s.text(Number::Hours), "72");
    assert_eq!(s.text(Number::Download), "", "no cap: the placeholder");
    assert!(s.drawn("network-folder-path").is_some());
    assert!(s.drawn("network-folder-change").is_some());
    s.tab(Tab::Connection);
    for off in [
        "network-listen:false",
        "network-dht:false",
        "network-lan:false",
    ] {
        assert!(s.drawn(off).is_some(), "{off}");
    }
    assert!(s.drawn("network-trackers:true").is_some());
    assert!(
        s.drawn("network-upnp:false").is_none(),
        "only while listening"
    );
    assert!(s.drawn("network-ports").is_none(), "only while listening");
    assert!(s.drawn("network-lan-warning").is_none());
    assert_eq!(s.calls(), 0, "opening applies nothing");
}

#[gpui::test]
fn each_switch_is_saved_and_applied_once(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.tab(Tab::Connection);
    s.click("network-dht:false");
    assert_eq!(s.calls(), 1);
    assert!(s.control.engine.network().dht);
    assert!(s.saved().network.dht);

    s.click("network-listen:false");
    assert_eq!(s.calls(), 2);
    assert!(matches!(
        s.control.engine.network().listen,
        torrent::Listen::On { ref ports, .. } if *ports == (6881..=6889)
    ));
    assert!(s.drawn("network-ports").is_some());
    s.click("network-upnp:false");
    assert_eq!(s.calls(), 3);
    assert!(s.control.engine.network().upnp);

    s.click("network-trackers:true");
    assert_eq!(s.calls(), 4);
    assert!(!s.control.engine.network().trackers);

    s.click("network-lan:false");
    assert_eq!(s.calls(), 5);
    assert!(s.control.engine.network().allow_lan);
    assert!(
        s.drawn("network-lan-warning").is_some(),
        "one short warning"
    );
    s.click("network-lan:true");
    assert!(s.drawn("network-lan-warning").is_none());

    s.click("network-listen:true");
    assert!(
        !s.control.engine.network().upnp,
        "no UPnP without a listener"
    );
    assert!(s.drawn("network-upnp:true").is_none());
    let saved = s.saved().network;
    assert!(saved.upnp, "the choice is kept for the next time");
    assert!(saved.dht && !saved.trackers && !saved.listen && !saved.allow_lan);
    assert_eq!(s.calls(), 7, "one apply per click");
}

#[gpui::test]
fn typed_numbers_apply_once_typing_pauses(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.type_in(Number::Download, "2048", Duration::from_millis(150));
    assert_eq!(s.calls(), 0, "not while typing");
    s.settle();
    assert_eq!(s.calls(), 1, "once for the whole number");
    assert_eq!(
        s.control.engine.network().rate_limits.download,
        std::num::NonZeroU32::new(2048 * 1024)
    );
    assert_eq!(s.saved().network.download_kib, 2048);

    // Enter applies at once, and the pause after it adds nothing.
    s.type_in(Number::Hours, "12", Duration::ZERO);
    let field = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::Hours).clone());
    field.update(s.cx, |_, cx| cx.emit(FieldEvent::Submit));
    s.cx.run_until_parked();
    assert_eq!(s.calls(), 2);
    s.settle();
    assert_eq!(s.calls(), 2);
    assert_eq!(
        s.control.engine.network().seeding.time,
        Some(Duration::from_hours(12))
    );

    // Empty is no limit; zero is no seeding.
    s.type_in(Number::Ratio, "", Duration::ZERO);
    s.type_in(Number::Hours, "0", Duration::ZERO);
    s.settle();
    assert_eq!(s.calls(), 3);
    assert_eq!(
        s.control.engine.network().seeding,
        torrent::SeedLimits {
            ratio: None,
            time: Some(Duration::ZERO),
        }
    );
    let saved = s.saved().network;
    assert_eq!((saved.seed_ratio, saved.seed_hours), (None, Some(0)));
    s.type_in(Number::Ratio, "1.5", Duration::ZERO);
    s.settle();
    assert_eq!(s.saved().network.seed_ratio, Some(150));
    assert_eq!(s.calls(), 4);
}

#[gpui::test]
fn a_typed_number_applies_when_its_field_loses_focus(cx: &mut TestAppContext) {
    let mut s = open(cx);
    // Focus events only reach an active window.
    s.cx.update(|window, _| window.activate_window());
    let elsewhere = s.cx.update(|_, cx| cx.focus_handle());
    assert!(s.drawn("network-upload").is_some());
    let field = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::Upload).clone());
    s.cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    // Focus changes reach their watchers as the window draws.
    let _ = s.drawn("network-upload");
    s.type_in(Number::Upload, "64", Duration::ZERO);
    assert_eq!(s.calls(), 0, "still typing");
    s.cx.update(|window, cx| window.focus(&elsewhere, cx));
    let _ = s.drawn("network-upload");
    assert_eq!(s.calls(), 1, "at once, not after the pause");
    assert_eq!(s.saved().network.upload_kib, 64);
    s.settle();
    assert_eq!(s.calls(), 1, "and only once");

    // Focus leaving with nothing typed applies nothing.
    s.cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    // Focus changes reach their watchers as the window draws.
    let _ = s.drawn("network-upload");
    s.cx.update(|window, cx| window.focus(&elsewhere, cx));
    let _ = s.drawn("network-upload");
    assert_eq!(s.calls(), 1);
}

#[gpui::test]
fn a_number_still_waiting_is_kept_when_the_section_goes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::load(path.clone())));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
    let control = Arc::new(FakeControl {
        engine: FakeEngine::new(),
        calls: Mutex::new(Vec::new()),
        root: Mutex::new(dir.path().join(".engine")),
        anime_root: Mutex::new(None),
        cache_root: None,
        in_use: Mutex::new(false),
        refuse: Mutex::new(false),
    });
    let services = cx.new(|_| Services::detached());
    let fake = Arc::clone(&control);
    let view = cx.new(|cx| {
        let mut n = NetworkView::new(services, cx);
        n.set_control(fake);
        n
    });
    let field = view.read_with(cx, |n, _| n.field(Number::Download).clone());
    field.update(cx, |f, cx| f.insert("512", cx));
    cx.run_until_parked();
    assert!(control.calls.lock().unwrap().is_empty(), "still typing");
    drop(view);
    // Dropped entities are released when effects next flush.
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(control.calls.lock().unwrap().len(), 1);
    assert_eq!(
        control.engine.network().rate_limits.download,
        std::num::NonZeroU32::new(512 * 1024)
    );
    assert_eq!(SettingsStore::load(path).get().network.download_kib, 512);

    // A wrong number is not saved on the way out.
    let services = cx.new(|_| Services::detached());
    let fake = Arc::clone(&control);
    let view = cx.new(|cx| {
        let mut n = NetworkView::new(services, cx);
        n.set_control(fake);
        n
    });
    let field = view.read_with(cx, |n, _| n.field(Number::Download).clone());
    field.update(cx, |f, cx| f.insert("x", cx));
    drop(view);
    // Dropped entities are released when effects next flush.
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(control.calls.lock().unwrap().len(), 1);
    assert_eq!(
        cx.update(|cx| Prefs::settings(cx).network.download_kib),
        512
    );
}

#[gpui::test]
fn a_cap_the_engine_raises_is_shown_and_saved_raised(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.type_in(Number::Upload, "4", Duration::ZERO);
    s.settle();
    assert_eq!(s.calls(), 1);
    assert_eq!(s.text(Number::Upload), "16", "the engine's 16 KiB/s");
    assert_eq!(s.saved().network.upload_kib, 16);
    s.settle();
    assert_eq!(s.calls(), 1, "showing the raised value applies nothing");
}

#[gpui::test]
fn a_change_the_engine_refuses_is_said_and_the_old_values_kept(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.type_in(Number::Download, "2048", Duration::ZERO);
    s.settle();
    assert_eq!(s.calls(), 1);
    *s.control.refuse.lock().unwrap() = true;

    s.type_in(Number::Download, "512", Duration::ZERO);
    s.settle();
    assert_eq!(s.calls(), 2);
    assert!(s.drawn("network-apply-error").is_some(), "in our words");
    assert_eq!(s.text(Number::Download), "2048", "the value in force");
    assert_eq!(s.prefs().download_kib, 2048);
    assert_eq!(s.saved().network.download_kib, 2048, "not saved");

    s.tab(Tab::Connection);
    s.click("network-dht:false");
    assert_eq!(s.calls(), 3);
    assert!(!s.prefs().dht);
    assert!(!s.saved().network.dht);
    assert!(
        s.drawn("network-dht:false").is_some(),
        "the switch goes back"
    );

    *s.control.refuse.lock().unwrap() = false;
    s.click("network-dht:false");
    assert!(s.saved().network.dht);
    assert!(
        s.drawn("network-apply-error").is_none(),
        "gone once one works"
    );
    s.settle();
    assert_eq!(s.calls(), 4, "nothing applied twice");
}

#[gpui::test]
fn wrong_numbers_are_said_under_their_field_and_not_applied(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.type_in(Number::Download, "fast", Duration::ZERO);
    assert_eq!(s.error(Number::Download), Some("network-error-whole"));
    assert!(s.drawn("network-download-error").is_some(), "at once");
    s.type_in(Number::Ratio, "1.234", Duration::ZERO);
    assert_eq!(s.error(Number::Ratio), Some("network-error-ratio"));
    s.type_in(Number::Hours, "9000", Duration::ZERO);
    assert_eq!(s.error(Number::Hours), Some("network-error-hours-high"));
    s.type_in(Number::Upload, "9999999", Duration::ZERO);
    assert_eq!(s.error(Number::Upload), Some("network-error-rate-high"));
    s.settle();
    assert_eq!(s.calls(), 0, "nothing applied while one is wrong");
    assert_eq!(s.saved().network, NetworkPrefs::default());

    for (which, text) in [
        (Number::Download, ""),
        (Number::Ratio, "2"),
        (Number::Hours, "48"),
        (Number::Upload, "100"),
    ] {
        s.type_in(which, text, Duration::ZERO);
    }
    assert!(Number::ALL.iter().all(|w| s.error(*w).is_none()));
    assert!(s.drawn("network-download-error").is_none());
    s.settle();
    assert_eq!(s.calls(), 1, "all at once, once right");

    s.tab(Tab::Connection);
    s.click("network-listen:false");
    let applied = s.calls();
    s.type_in(Number::PortFrom, "70000", Duration::ZERO);
    assert_eq!(s.error(Number::PortFrom), Some("network-error-port"));
    assert!(s.drawn("network-port-from-error").is_some());
    // A typo over a good saved range: the saved one stays in use, so
    // the line names no other ports.
    let line = s.ports_line().expect("a line under the ports");
    assert!(!line.contains("6881"), "{line}");
    s.type_in(Number::PortFrom, "80", Duration::ZERO);
    assert_eq!(
        s.error(Number::PortFrom),
        Some("network-error-port"),
        "privileged"
    );
    s.type_in(Number::PortFrom, "9000", Duration::ZERO);
    s.type_in(Number::PortTo, "8000", Duration::ZERO);
    assert_eq!(s.error(Number::PortTo), Some("network-error-port-order"));
    s.settle();
    assert_eq!(s.calls(), applied);
    s.type_in(Number::PortTo, "9010", Duration::ZERO);
    s.settle();
    assert_eq!(s.calls(), applied + 1);
    assert_eq!(
        s.saved().network.ports,
        PortRange {
            from: 9000,
            to: 9010
        }
        .into()
    );
}

#[gpui::test]
fn the_section_draws_nothing_while_idle(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.type_in(Number::Download, "512", Duration::ZERO);
    s.settle();
    let frames = |s: &mut Screen<'_>| s.network.read_with(s.cx, |n, _| n.frames);
    let settled = frames(&mut s);
    assert!(settled > 0);
    for _ in 0..10 {
        s.cx.executor().advance_clock(Duration::from_secs(3));
        s.cx.run_until_parked();
    }
    assert_eq!(frames(&mut s), settled, "no frame without a change");
}

#[gpui::test]
fn a_new_folder_takes_new_downloads_and_waits_for_old_ones(cx: &mut TestAppContext) {
    let mut s = open(cx);
    let books = s.dir.path().join("Books");
    std::fs::create_dir(&books).unwrap();
    let books = books.canonicalize().unwrap();

    *s.control.in_use.lock().unwrap() = true;
    s.click("network-folder-change");
    assert!(s.cx.did_prompt_for_paths());
    let chosen = books.clone();
    s.cx.simulate_path_prompt_response(move |o| {
        assert!(o.directories && !o.files && !o.multiple);
        Some(vec![chosen])
    });
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Manga)),
        Some(FolderProblem::InUse)
    );
    assert!(s.drawn("network-folder-error").is_some());
    assert_eq!(s.saved().library.downloads_folder, None, "unchanged");

    *s.control.in_use.lock().unwrap() = false;
    s.network
        .update(s.cx, |n, cx| n.use_folder(Folder::Manga, &books, cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Manga)),
        None
    );
    assert_eq!(s.saved().library.downloads_folder, Some(books.clone()));
    assert_eq!(s.control.engine_root(), books.join(".engine"));
    assert_eq!(s.calls(), 0, "a folder is not a network change");

    // Inside the engine's folder, or a system one: refused here.
    let inside = books.join(".engine").join("x");
    std::fs::create_dir_all(&inside).unwrap();
    // `/` or the drive's root, and `/etc` or `C:\Windows`.
    let root = s.dir.path().ancestors().last().unwrap().to_owned();
    #[cfg(unix)]
    let system = PathBuf::from("/etc");
    #[cfg(not(unix))]
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    for (path, problem) in [
        (inside, FolderProblem::InsideEngine),
        (root, FolderProblem::System),
        (system, FolderProblem::System),
        (PathBuf::from("relative"), FolderProblem::NotAbsolute),
        (s.dir.path().join("missing"), FolderProblem::NotAFolder),
    ] {
        s.network
            .update(s.cx, |n, cx| n.use_folder(Folder::Manga, &path, cx));
        s.cx.run_until_parked();
        assert_eq!(
            s.network
                .read_with(s.cx, |n, _| n.folder_error(Folder::Manga)),
            Some(problem),
            "{path:?}"
        );
    }
    assert_eq!(s.control.engine_root(), books.join(".engine"));

    // A folder the system empties is said as such.
    let gone = Volatile::from_mountinfo("", vec![books.clone()]);
    s.network.update(s.cx, |n, cx| {
        n.set_volatile(gone);
        n.use_folder(Folder::Manga, &books, cx);
    });
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Manga)),
        Some(FolderProblem::Volatile)
    );
    assert!(s.drawn("network-folder-error").is_some());
}

/// The anime folder row, under the manga one: it moves the anime root
/// only, under the same rules, and never onto or into the manga folder.
#[gpui::test]
fn the_anime_folder_has_its_own_row(cx: &mut TestAppContext) {
    let mut s = open(cx);
    assert!(s.drawn("network-folder-path").is_some());
    assert!(s.drawn("network-anime-folder-path").is_some());
    let manga = s.drawn("network-folder-path").unwrap();
    let anime = s.drawn("network-anime-folder-path").unwrap();
    assert!(anime.top() > manga.top(), "anime goes under manga");
    let shows = s.dir.path().join("Shows");
    std::fs::create_dir(&shows).unwrap();
    let shows = shows.canonicalize().unwrap();

    s.click("network-anime-folder-change");
    assert!(s.cx.did_prompt_for_paths());
    let chosen = shows.clone();
    s.cx.simulate_path_prompt_response(move |o| {
        assert!(o.directories && !o.files && !o.multiple);
        Some(vec![chosen])
    });
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Anime)),
        None
    );
    assert_eq!(
        s.saved().library.anime_downloads_folder,
        Some(shows.clone())
    );
    assert_eq!(s.control.anime_engine_root(), Some(shows.join(".engine")));
    assert_eq!(s.saved().library.downloads_folder, None, "manga unchanged");
    assert_eq!(
        s.control.engine_root(),
        s.dir.path().join("Manga").join(".engine")
    );

    // While downloads use it, it stays.
    let later = s.dir.path().join("Later");
    std::fs::create_dir(&later).unwrap();
    *s.control.in_use.lock().unwrap() = true;
    s.network
        .update(s.cx, |n, cx| n.use_folder(Folder::Anime, &later, cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Anime)),
        Some(FolderProblem::InUse)
    );
    assert!(s.drawn("network-anime-folder-error").is_some());
    assert!(s.drawn("network-folder-error").is_none(), "only its row");
    assert_eq!(
        s.saved().library.anime_downloads_folder,
        Some(shows.clone())
    );
    *s.control.in_use.lock().unwrap() = false;

    // The two folders never hold one another, either way round.
    let books = s.dir.path().join("Books");
    std::fs::create_dir_all(books.join("Shows")).unwrap();
    let books = books.canonicalize().unwrap();
    s.network
        .update(s.cx, |n, cx| n.use_folder(Folder::Manga, &books, cx));
    s.cx.run_until_parked();
    assert_eq!(s.saved().library.downloads_folder, Some(books.clone()));
    for (path, problem) in [
        (books.clone(), FolderProblem::OverlapsManga),
        (books.join("Shows"), FolderProblem::OverlapsManga),
        (
            s.dir.path().canonicalize().unwrap(),
            FolderProblem::OverlapsManga,
        ),
    ] {
        s.network
            .update(s.cx, |n, cx| n.use_folder(Folder::Anime, &path, cx));
        s.cx.run_until_parked();
        assert_eq!(
            s.network
                .read_with(s.cx, |n, _| n.folder_error(Folder::Anime)),
            Some(problem),
            "{path:?}"
        );
    }
    s.network
        .update(s.cx, |n, cx| n.use_folder(Folder::Manga, &shows, cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Manga)),
        Some(FolderProblem::OverlapsAnime)
    );
    assert_eq!(s.saved().library.anime_downloads_folder, Some(shows));
    assert_eq!(s.saved().library.downloads_folder, Some(books));
}

/// The engine refuses to start on a library folder that holds the
/// stream cache or sits in it (`torrent`'s root check), and then no
/// download runs at all: neither folder may be one.
#[gpui::test]
fn no_folder_holds_the_stream_cache_or_sits_in_it(cx: &mut TestAppContext) {
    let s = open(cx);
    let cache = s.dir.path().join("cache");
    std::fs::create_dir(&cache).unwrap();
    let cache = cache.canonicalize().unwrap();
    let inside = cache.join("stream").join("inside");
    for which in Folder::ALL {
        // The cache root need not exist yet to be held.
        let _ = std::fs::remove_dir_all(cache.join("stream"));
        let held = cache.clone();
        s.network
            .update(s.cx, |n, cx| n.use_folder(which, &held, cx));
        s.cx.run_until_parked();
        assert_eq!(
            s.network.read_with(s.cx, |n, _| n.folder_error(which)),
            Some(FolderProblem::OverlapsCache),
            "{which:?} holding the cache"
        );
        std::fs::create_dir_all(&inside).unwrap();
        for path in [cache.join("stream"), inside.clone()] {
            s.network
                .update(s.cx, |n, cx| n.use_folder(which, &path, cx));
            s.cx.run_until_parked();
            assert_eq!(
                s.network.read_with(s.cx, |n, _| n.folder_error(which)),
                Some(FolderProblem::OverlapsCache),
                "{which:?} {path:?}"
            );
        }
    }
    assert_eq!(s.saved().library.downloads_folder, None);
    assert_eq!(s.saved().library.anime_downloads_folder, None);
    assert_eq!(
        s.control.anime_engine_root(),
        Some(s.dir.path().join("Anime").join(".engine")),
        "the engine root did not move"
    );
    assert_eq!(
        s.control.engine_root(),
        s.dir.path().join("Manga").join(".engine")
    );
    // A folder beside the cache is fine.
    let beside = s.dir.path().join("Shows");
    std::fs::create_dir(&beside).unwrap();
    s.network
        .update(s.cx, |n, cx| n.use_folder(Folder::Anime, &beside, cx));
    s.cx.run_until_parked();
    assert_eq!(
        s.network
            .read_with(s.cx, |n, _| n.folder_error(Folder::Anime)),
        None
    );
}

#[gpui::test]
fn without_a_picker_a_path_can_be_typed(cx: &mut TestAppContext) {
    let mut s = open(cx);
    let books = s.dir.path().join("Books");
    std::fs::create_dir(&books).unwrap();
    assert!(s.drawn("network-folder-typed").is_none());
    s.network.update(s.cx, |n, cx| {
        n.no_picker(Folder::Manga, cx);
    });
    assert!(s.drawn("network-folder-typed").is_some());
    let field = s
        .network
        .read_with(s.cx, |n, _| n.path_field(Folder::Manga).clone());
    let typed = books.display().to_string();
    field.update(s.cx, |f, cx| f.insert(&typed, cx));
    s.click("network-folder-use");
    assert_eq!(
        s.saved().library.downloads_folder,
        Some(books.canonicalize().unwrap())
    );
    assert!(s.drawn("network-folder-typed").is_none());
}

#[cfg(unix)]
#[test]
fn folders_are_checked_before_use() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let engine = home.join("Manga").join(".engine");
    std::fs::create_dir_all(engine.join("abc")).unwrap();
    std::fs::create_dir_all(home.join("Books")).unwrap();
    let check = |p: &Path| check_folder(p, Some(&engine), Some(&home), &Volatile::none());
    assert!(check(&home.join("Books")).is_ok());
    assert!(check(&home.join("Manga")).is_ok(), "the folder above it");
    assert_eq!(check(&engine), Err(FolderProblem::InsideEngine));
    assert_eq!(check(&engine.join("abc")), Err(FolderProblem::InsideEngine));
    assert_eq!(check(&home), Err(FolderProblem::System), "home itself");
    assert_eq!(check(Path::new("/usr/share")), Err(FolderProblem::System));
    assert_eq!(check(Path::new("/proc")), Err(FolderProblem::System));
    // Another engine root, as one left on a disk used before.
    let old = home.join("Old").join(".engine").join("abc");
    std::fs::create_dir_all(&old).unwrap();
    assert_eq!(check(&old), Err(FolderProblem::InsideEngine));
    // The current root, whatever its name.
    let root = home.join("Store");
    std::fs::create_dir_all(root.join("abc")).unwrap();
    assert_eq!(
        check_folder(
            &root.join("abc"),
            Some(&root),
            Some(&home),
            &Volatile::none()
        ),
        Err(FolderProblem::InsideEngine)
    );
    for (path, system) in [
        ("/run/media/someone/Disk", false),
        ("/run/user/1000", true),
        ("/var/lib/x", true),
        ("/var/tmp/x", false),
        ("/usrlocal", false),
    ] {
        assert_eq!(is_system(Path::new(path)), system, "{path}");
    }
}

#[test]
fn folders_the_system_empties_are_refused() {
    let table = "\
22 1 0:21 / / rw,relatime shared:1 - btrfs /dev/sda2 rw
30 22 0:25 / /tmp rw,nosuid shared:5 - tmpfs tmpfs rw
31 22 0:26 / /mnt/fast\\040disk rw shared:6 - ramfs none rw
32 31 8:17 / /mnt/fast\\040disk/inner rw shared:7 - ext4 /dev/sdb1 rw
33 22 0:27 / /mnt/scratch rw shared:8 - ext4 /dev/sdc1 rw
34 33 0:28 / /mnt/scratch rw shared:9 - tmpfs tmpfs rw
35 22 0:29 / /home/someone/mem rw - tmpfs tmpfs rw
";
    let volatile = Volatile::from_mountinfo(table, vec!["/var/tmp".into()]);
    for (path, gone) in [
        ("/home/someone/Books", false),
        ("/tmp/x", true),
        ("/tmpfiles", false),
        ("/mnt/fast disk/x", true),
        ("/mnt/fast disk/inner/x", false),
        ("/mnt/scratch/x", true),
        ("/home/someone/mem", true),
        ("/home/someone/memory", false),
        ("/var/tmp", true),
        ("/var/tmp/nimbus", true),
        ("/var/tmpx", false),
    ] {
        assert_eq!(volatile.contains(Path::new(path)), gone, "{path}");
    }
    assert!(!Volatile::none().contains(Path::new("/tmp")));
    // A broken line is skipped, not taken as a mount.
    let broken = Volatile::from_mountinfo("1 2 3\n4 5 6 / /x rw tmpfs\n", Vec::new());
    assert!(!broken.contains(Path::new("/x")));
    assert_eq!(unescape(r"a\040b\134c\0"), "a b\\c\\0");
    assert_eq!(unescape("x101"), "x101", "digits alone are not an escape");

    // As the check sees them: links resolved first.
    let dir = tempfile::tempdir().unwrap();
    let books = dir.path().join("Books");
    std::fs::create_dir(&books).unwrap();
    let real = books.canonicalize().unwrap();
    let here = Volatile::from_mountinfo("", vec![real.clone()]);
    assert_eq!(
        check_folder(&books, None, None, &here),
        Err(FolderProblem::Volatile)
    );
    assert_eq!(
        check_folder(&books, None, None, &Volatile::none()),
        Ok(real)
    );
    // This system's own table reads, and its /tmp is never a choice.
    // Linux only: there is no mount table to read elsewhere.
    #[cfg(target_os = "linux")]
    {
        let system = Volatile::system();
        assert!(system.contains(Path::new("/tmp/x")));
        assert!(
            system
                .mounts
                .iter()
                .any(|(point, _)| point == Path::new("/")),
            "the mount table was read: {:?}",
            system.mounts
        );
    }
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_to_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("Locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let check = check_folder(&locked, None, None, &Volatile::none());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Permissions do not bind the superuser.
    if !rustix::process::geteuid().is_root() {
        assert_eq!(check, Err(FolderProblem::NotWritable));
    }
    assert!(check_folder(&locked, None, None, &Volatile::none()).is_ok());
}

#[gpui::test]
fn one_apply_runs_at_a_time_and_the_last_change_wins(cx: &mut TestAppContext) {
    let s = open(cx);
    s.network.update(s.cx, |n, cx| {
        n.flip(cx, |p| p.dht = true);
        n.flip(cx, |p| p.trackers = false);
        n.flip(cx, |p| p.allow_lan = true);
    });
    s.cx.run_until_parked();
    assert_eq!(
        s.calls(),
        2,
        "the first, then the two made meanwhile as one"
    );
    let engine = s.control.engine.network();
    assert!(engine.dht && !engine.trackers && engine.allow_lan);
    assert_eq!(s.saved().network.engine_settings(), engine);
}

/// Links are followed before any check: a link is judged by the folder
/// it leads to.
#[cfg(unix)]
#[test]
fn a_link_is_checked_as_the_folder_it_leads_to() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let engine = home.join("Manga").join(".engine");
    std::fs::create_dir_all(engine.join("abc")).unwrap();
    std::fs::create_dir_all(home.join("Books")).unwrap();
    let check = |p: &Path| check_folder(p, Some(&engine), Some(&home), &Volatile::none());
    let link = |name: &str, to: &Path| {
        let at = home.join(name);
        symlink(to, &at).unwrap();
        at
    };
    assert_eq!(
        check(&link("into-engine", &engine.join("abc"))),
        Err(FolderProblem::InsideEngine)
    );
    assert_eq!(
        check(&link("system", Path::new("/usr/share"))),
        Err(FolderProblem::System)
    );
    assert_eq!(check(&link("home", &home)), Err(FolderProblem::System));
    // A disk that is away leaves a link to nothing.
    assert_eq!(
        check(&link("away", &dir.path().join("unmounted"))),
        Err(FolderProblem::NotAFolder)
    );
    let books = check(&link("books", &home.join("Books"))).unwrap();
    assert_eq!(books, home.join("Books").canonicalize().unwrap());
}

#[test]
fn numbers_read_as_typed() {
    assert_eq!(parse_ratio("1"), Ok(Some(100)));
    assert_eq!(parse_ratio("1.5"), Ok(Some(150)));
    assert_eq!(parse_ratio("1,25"), Ok(Some(125)), "a decimal comma");
    assert_eq!(parse_ratio(".5"), Ok(Some(50)));
    assert_eq!(parse_ratio(" "), Ok(None));
    assert_eq!(parse_ratio("0"), Ok(Some(0)));
    assert_eq!(parse_ratio("1.234"), Err("network-error-ratio"));
    assert_eq!(parse_ratio("-1"), Err("network-error-ratio"));
    assert_eq!(parse_ratio("."), Err("network-error-ratio"));
    assert_eq!(parse_ratio("101"), Err("network-error-ratio-high"));
    assert_eq!(
        parse_ratio("99999999999999999999"),
        Err("network-error-ratio-high")
    );
    for h in [0, 5, 50, 100, 150, 175, 1234] {
        assert_eq!(parse_ratio(&ratio_text(h)), Ok(Some(h)), "{h}");
    }
    assert_eq!(ratio_text(150), "1.5");
    assert_eq!(ratio_text(105), "1.05");
    assert_eq!(parse_port("6881"), Ok(6881));
    assert_eq!(parse_port("0"), Err("network-error-port"));
    assert_eq!(parse_port("1023"), Err("network-error-port"), "privileged");
    assert_eq!(parse_port("1024"), Ok(1024));
    assert_eq!(parse_port("65535"), Ok(65535));
    assert_eq!(parse_port(" 6881 "), Ok(6881), "spaces around");
    assert_eq!(parse_port("68 81"), Err("network-error-port"));
    assert_eq!(parse_ratio("100"), Ok(Some(MAX_SEED_RATIO)));
    assert_eq!(parse_ratio("100.01"), Err("network-error-ratio-high"));
    assert_eq!(parse_ratio("1."), Ok(Some(100)));
    assert_eq!(parse_ratio("1.2.3"), Err("network-error-ratio"));

    // Each limit at its highest, and one past it.
    let texts = |download: &str, hours: &str, from: &str, to: &str| {
        [
            download.to_owned(),
            String::new(),
            String::new(),
            hours.to_owned(),
            from.to_owned(),
            to.to_owned(),
        ]
    };
    let listening = NetworkPrefs {
        listen: true,
        ..NetworkPrefs::default()
    };
    let top = read_numbers(
        &texts(
            &MAX_RATE_KIB.to_string(),
            &MAX_SEED_HOURS.to_string(),
            "7000",
            "7000",
        ),
        listening,
    )
    .expect("the highest values, and a range of one port");
    assert_eq!(
        (top.download_kib, top.seed_hours, top.ports),
        (
            MAX_RATE_KIB,
            Some(MAX_SEED_HOURS),
            PortRange {
                from: 7000,
                to: 7000
            }
            .into()
        )
    );
    let errors = read_numbers(
        &texts(
            &(MAX_RATE_KIB + 1).to_string(),
            &(MAX_SEED_HOURS + 1).to_string(),
            "7001",
            "7000",
        ),
        listening,
    )
    .unwrap_err();
    assert_eq!(
        errors[Number::Download.index()],
        Some("network-error-rate-high")
    );
    assert_eq!(
        errors[Number::Hours.index()],
        Some("network-error-hours-high")
    );
    assert_eq!(
        errors[Number::PortTo.index()],
        Some("network-error-port-order")
    );
    assert_eq!(
        errors[Number::PortFrom.index()],
        None,
        "said once, under the last"
    );
    // A range not in use blocks nothing.
    let quiet =
        read_numbers(&texts("", "", "x", "0"), NetworkPrefs::default()).expect("not listening");
    assert_eq!(quiet.ports, PortRange::DEFAULT.into());
    assert_eq!(parse_port("65536"), Err("network-error-port"));
    assert_eq!(parse_port(""), Err("network-error-port"));
}

/// Every control of the section lies inside `[left, right]` and has room.
fn controls_within(s: &mut Screen<'_>, left: gpui::Pixels, right: gpui::Pixels, width: f32) {
    let general = [
        "network-tab-general",
        "network-tab-connection",
        "network-where",
        "network-folder-path",
        "network-folder-change",
        "network-seeding",
        "network-ratio",
        "network-hours",
        "network-speed",
        "network-download",
        "network-upload",
    ];
    let connection = [
        "network-connections",
        "network-listen:true",
        "network-ports",
        "network-port-from",
        "network-port-to",
        "network-upnp:false",
        "network-peers",
        "network-dht:false",
        "network-trackers:true",
        "network-lan:false",
    ];
    for (tab, selectors) in [
        (Tab::General, &general[..]),
        (Tab::Connection, &connection[..]),
    ] {
        s.tab(tab);
        for selector in selectors {
            let b = s
                .drawn(selector)
                .unwrap_or_else(|| panic!("{width}: {selector} is not drawn"));
            assert!(
                b.left() >= left - px(0.5) && b.right() <= right + px(0.5),
                "{width}: {selector} {b:?} leaves {left:?}..{right:?}"
            );
            assert!(b.size.width > px(0.0), "{width}: {selector} is squeezed");
        }
    }
}

#[gpui::test]
fn the_section_fits_a_narrow_window_and_stays_centred_on_a_wide_one(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.tab(Tab::Connection);
    s.click("network-listen:false");
    for width in [360.0, 2560.0] {
        s.cx.simulate_resize(size(px(width), px(1200.0)));
        let content = s.drawn("settings-content").expect("drawn");
        let section = s.drawn("network").expect("drawn");
        assert!(
            section.left() >= px(0.0) && section.right() <= px(width),
            "{width}: {section:?}"
        );
        let (l, r) = (content.left(), px(width) - content.right());
        assert!((l - r).abs() <= px(1.0), "{width}: centred, {l:?} {r:?}");
        if width > 2000.0 {
            assert!(
                section.size.width <= px(760.5),
                "{width}: it does not stretch, {section:?}"
            );
        }
        controls_within(&mut s, section.left(), section.right(), width);
    }
}

/// Presses and lets go of `key`, as a keyboard does: a control clicks
/// on the release.
fn press(s: &mut Screen<'_>, key: &'static str) {
    s.cx.simulate_keystrokes(key);
    s.cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
    });
    s.cx.run_until_parked();
}

#[gpui::test]
fn the_keyboard_walks_the_section_in_order(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.cx.update(|window, _| window.activate_window());
    let focused = |s: &mut Screen<'_>, which: Number| {
        let field = s.network.read_with(s.cx, |n, _| n.field(which).clone());
        s.cx.update(|window, cx| {
            gpui::Focusable::focus_handle(field.read(cx), cx).is_focused(window)
        })
    };
    let mut presses = 0;
    while !focused(&mut s, Number::Ratio) {
        s.cx.simulate_keystrokes("tab");
        presses += 1;
        assert!(presses < 64, "Tab never reaches the ratio");
    }
    let field = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::Ratio).clone());
    s.drawn("network");
    assert_eq!(
        field.read_with(s.cx, |f, _| f.drawn_focused()),
        Some(true),
        "the focused field shows it"
    );
    // The folder's Change… comes just before: Enter opens the picker.
    s.cx.simulate_keystrokes("shift-tab");
    press(&mut s, "enter");
    assert!(s.cx.did_prompt_for_paths());
    s.cx.simulate_path_prompt_response(|_| None);
    s.cx.run_until_parked();
    s.cx.simulate_keystrokes("tab");
    for next in [Number::Hours, Number::Download, Number::Upload] {
        s.cx.simulate_keystrokes("tab");
        assert!(focused(&mut s, next), "{next:?} after the one before");
    }

    // The connection switches, in order, each flipped with Space.
    s.tab(Tab::Connection);
    s.click("network-listen:false");
    let port_to = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::PortTo).clone());
    s.cx.update(|window, cx| {
        window.focus(&gpui::Focusable::focus_handle(port_to.read(cx), cx), cx);
    });
    for (selector, check) in [
        (
            "network-upnp",
            (|p: &NetworkPrefs| p.upnp) as fn(&NetworkPrefs) -> bool,
        ),
        ("network-dht", |p| p.dht),
        ("network-trackers", |p| !p.trackers),
        ("network-lan", |p| p.allow_lan),
    ] {
        s.cx.simulate_keystrokes("tab");
        press(&mut s, "space");
        let prefs = s.prefs();
        assert!(check(&prefs), "{selector} is next and Space flips it");
    }
}

/// The ring a keyboard focus draws lies whole inside the section, at
/// the narrowest width, around every switch and button.
#[gpui::test]
fn the_focus_ring_shows_whole_around_switches_and_buttons(cx: &mut TestAppContext) {
    let mut s = open(cx);
    s.cx.simulate_resize(size(px(360.0), px(1200.0)));
    s.cx.update(|window, _| window.activate_window());
    let ring_inside = |s: &mut Screen<'_>, selector: &str| {
        assert!(
            s.cx.update(|window, _| window.last_input_was_keyboard()),
            "{selector}: a keyboard focus, which shows the ring"
        );
        let section = s.drawn("network").expect("drawn");
        let b = s
            .drawn(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        let ring = crate::ui::FOCUS_RING;
        assert!(
            b.left() - ring >= section.left() - px(0.01)
                && b.right() + ring <= section.right() + px(0.01)
                && b.top() - ring >= section.top() - px(0.01),
            "{selector}: the ring of {b:?} leaves {section:?}"
        );
    };
    let ratio = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::Ratio).clone());
    s.cx.update(|window, cx| {
        window.focus(&gpui::Focusable::focus_handle(ratio.read(cx), cx), cx);
    });
    s.cx.simulate_keystrokes("shift-tab");
    ring_inside(&mut s, "network-folder-change");
    press(&mut s, "enter");
    assert!(s.cx.did_prompt_for_paths(), "the ring was on Change…");
    s.cx.simulate_path_prompt_response(|_| None);
    s.cx.run_until_parked();

    s.tab(Tab::Connection);
    s.click("network-listen:false");
    let port_to = s
        .network
        .read_with(s.cx, |n, _| n.field(Number::PortTo).clone());
    s.cx.update(|window, cx| {
        window.focus(&gpui::Focusable::focus_handle(port_to.read(cx), cx), cx);
    });
    for (selector, flipped) in [
        ("network-upnp:false", "network-upnp:true"),
        ("network-dht:false", "network-dht:true"),
        ("network-trackers:true", "network-trackers:false"),
        ("network-lan:false", "network-lan:true"),
    ] {
        s.cx.simulate_keystrokes("tab");
        ring_inside(&mut s, selector);
        press(&mut s, "space");
        assert!(
            s.drawn(flipped).is_some(),
            "the ring was on {selector}: Space flipped it"
        );
    }
}

#[gpui::test]
fn a_broken_saved_range_shows_as_saved_with_its_error(cx: &mut TestAppContext) {
    let mut s = open_saved(
        cx,
        Some("[network]\nlisten = true\nports = { from = 70000, to = 6889 }\n"),
    );
    s.tab(Tab::Connection);
    // The saved value, not the default range the engine uses meanwhile.
    assert_eq!(s.text(Number::PortFrom), "70000");
    assert_eq!(s.text(Number::PortTo), "6889");
    assert_eq!(s.error(Number::PortFrom), Some("network-error-port"));
    assert!(s.drawn("network-port-from-error").is_some());
    // The engine listens on the default range meanwhile, and says so.
    let line = s.ports_line().expect("a line under the ports");
    assert!(line.contains("6881–6889"), "{line}");
    // Another switch is saved; the range is kept as it was.
    s.click("network-dht:false");
    let saved = s.saved().network;
    assert!(saved.dht);
    assert_eq!(
        saved.ports,
        crate::settings::SavedPorts::Unreadable {
            from: Some(70_000),
            to: Some(6889)
        }
    );
    assert_eq!(s.error(Number::PortFrom), Some("network-error-port"));
    // A range typed in its place is the one saved.
    s.type_in(Number::PortFrom, "6881", Duration::ZERO);
    assert_eq!(s.error(Number::PortFrom), None);
    s.settle();
    assert_eq!(s.ports_line(), None);
    assert_eq!(
        s.saved().network.ports,
        PortRange {
            from: 6881,
            to: 6889
        }
        .into()
    );
}

#[gpui::test]
fn a_saved_range_in_the_wrong_order_shows_with_its_error(cx: &mut TestAppContext) {
    let mut s = open_saved(
        cx,
        Some("[network]\nlisten = true\nports = { from = 9000, to = 10 }\n"),
    );
    s.tab(Tab::Connection);
    assert_eq!(s.text(Number::PortFrom), "9000");
    assert_eq!(s.text(Number::PortTo), "10");
    assert_eq!(s.error(Number::PortTo), Some("network-error-port"));
    assert_eq!(s.calls(), 0, "opening applies nothing");
}

#[gpui::test]
fn a_broken_saved_range_says_nothing_while_not_listening(cx: &mut TestAppContext) {
    let mut s = open_saved(
        cx,
        Some("[network]\nports = { from = -1, to = \"high\" }\n"),
    );
    assert!(Number::ALL.iter().all(|w| s.error(*w).is_none()));
    s.tab(Tab::Connection);
    s.click("network-listen:false");
    // Shown once it is used: as saved, an end that is not a number empty.
    assert_eq!(s.text(Number::PortFrom), "-1");
    assert_eq!(s.text(Number::PortTo), "");
    assert_eq!(s.error(Number::PortFrom), Some("network-error-port"));
    assert_eq!(s.error(Number::PortTo), Some("network-error-port"));
    assert!(s.saved().network.listen);
    assert_eq!(
        s.saved().network.ports,
        crate::settings::SavedPorts::Unreadable {
            from: Some(-1),
            to: None
        }
    );
}
