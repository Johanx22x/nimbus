// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Start-up: single instance, settings, globals, key bindings and the main
//! window.

use std::{cell::RefCell, path::PathBuf, process::ExitCode, rc::Rc, sync::Arc};

use domain::product;
use gpui::{
    App, AppContext as _, Bounds, KeyBinding, Pixels, TitlebarOptions, WindowBounds, WindowOptions,
    actions, point, px, size,
};

use crate::{
    desktop::{
        instance::{self, Bus, InstanceConfig, InstanceEvent, Request, Startup},
        portal,
    },
    i18n::Translate,
    images::{DEFAULT_BUDGET, ImageCache, Lanes},
    logfile::{self, LogSink},
    prefs::{self, Prefs},
    services::{
        self, Services,
        covers::{CoverMode, Covers},
        quit::{QUIT_WAIT, QuitWork},
        session::LazyKeyring,
    },
    settings::{Settings, SettingsStore, WindowGeometry},
    theme::Theme,
    ui::{palette::TogglePalette, reading::CloseReading, root::AppRoot, sidebar::ToggleSidebar},
};

actions!(
    shell,
    [
        /// Go to the previous screen.
        GoBack,
        /// Go to the next screen.
        GoForward,
        /// Show the library.
        ShowLibrary,
        /// Show the settings.
        ShowSettings,
        /// Show the tracker account.
        ShowAccount,
        /// Quit the app.
        Quit,
    ]
);

/// The default key bindings, the reader's included. `alt-left`/`alt-right`
/// match browsers and file managers; the mouse's back and forward buttons
/// work too.
#[must_use]
pub fn key_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("ctrl-1", ShowLibrary, None),
        KeyBinding::new("ctrl-k", TogglePalette, None),
        // Text fields have no use for it: they move by word with ctrl and
        // the arrows, not with ctrl-b.
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-,", ShowSettings, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("escape", CloseReading, None),
    ];
    bindings.extend(crate::reader_view::key_bindings());
    bindings.extend(crate::ui::video_controls::key_bindings());
    bindings.extend(crate::ui::focus_key_bindings());
    bindings
}

/// Default window size when nothing was saved.
const DEFAULT_SIZE: (f32, f32) = (1280.0, 800.0);

/// The command line: links to open, and the flag D-Bus activation passes.
///
/// Reads the activation token too, for a hand-off to a running instance.
/// GPUI takes the same token for its own first window, so this must run
/// before the platform is created.
fn parse_args(args: impl IntoIterator<Item = String>) -> Request {
    let mut request = Request::default();
    for arg in args {
        match arg.as_str() {
            // The service file starts us this way (GApplication's
            // convention); the Activate or Open call follows on the bus.
            "--gapplication-service" => {}
            flag if flag.starts_with('-') => tracing::warn!("unknown option {flag:?} ignored"),
            _ => request.uris.push(arg),
        }
    }
    request.activation_token = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .or_else(|| std::env::var("DESKTOP_STARTUP_ID").ok())
        .filter(|t| !t.is_empty());
    request
}

/// The HTTP clients' crates whose `trace` output holds whole requests:
/// ureq logs each URL with its query, and ureq-proto dumps every byte
/// sent, so a tracker token or a feed key would reach the log of anyone
/// who runs with `RUST_LOG=trace` to file a bug report. The download
/// engine brings its own HTTP stack for trackers (reqwest on hyper, h2
/// and rustls), whose traces hold tracker URLs, which can carry a
/// personal key, and the bytes on the wire.
const WIRE_TARGETS: [&str; 7] = [
    "ureq",
    "ureq_proto",
    "reqwest",
    "hyper",
    "hyper_util",
    "h2",
    "rustls",
];

/// The download engine's crates, dropped at every level: librqbit logs
/// torrent file names up to `error` and tracker URLs at `debug`
/// (`crates/torrent/src/engine.rs`). The engine reports through its
/// stats and failures instead. Any other `librqbit_` crate is dropped
/// too ([`is_engine_target`]).
const ENGINE_TARGETS: [&str; 11] = [
    "librqbit",
    "librqbit_core",
    "librqbit_dht",
    "librqbit_tracker_comms",
    "librqbit_peer_protocol",
    "librqbit_utp",
    "librqbit_upnp",
    "librqbit_lsd",
    "librqbit_dualstack_sockets",
    "librqbit_bencode",
    "librqbit_buffers",
];

/// Whether `target` is the crate `crate_name` or one of its modules.
fn in_crate(target: &str, crate_name: &str) -> bool {
    target
        .strip_prefix(crate_name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
}

/// Whether an event comes from one of [`WIRE_TARGETS`] at `trace` level.
fn is_wire_trace(meta: &tracing::Metadata<'_>) -> bool {
    *meta.level() == tracing::Level::TRACE
        && WIRE_TARGETS
            .iter()
            .any(|crate_name| in_crate(meta.target(), crate_name))
}

/// Whether an event comes from the download engine, at any level.
fn is_engine_target(meta: &tracing::Metadata<'_>) -> bool {
    let target = meta.target();
    target.starts_with("librqbit_")
        || ENGINE_TARGETS
            .iter()
            .any(|crate_name| in_crate(target, crate_name))
}

/// A filter that drops [`is_wire_trace`] and [`is_engine_target`]
/// events whatever `RUST_LOG` asks for.
fn no_wire_trace() -> tracing_subscriber::filter::FilterFn<impl Fn(&tracing::Metadata<'_>) -> bool>
{
    tracing_subscriber::filter::filter_fn(|meta| !is_wire_trace(meta) && !is_engine_target(meta))
}

/// Logs to stderr and to `file`, as `RUST_LOG` says (warnings, and the
/// app's own information, by default), never the HTTP wire traces nor
/// anything the download engine logs. The player helper's own lines
/// (`player::helper`) show by default too: there are none unless
/// `NIMBUS_DEBUG_AVSYNC=1` asks for its A/V sync readout. The file side
/// writes nothing until [`start_log_file`] attaches a file.
fn init_logging(file: LogSink) {
    use tracing_subscriber::util::SubscriberInitExt as _;
    subscriber(
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new("warn,app=info,player::helper=info")
        }),
        std::io::stderr,
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        move || file.clone(),
    )
    .init();
}

/// Starts this run's log file (`crate::logfile`). Only the primary
/// instance calls it: a launch that hands its request over must not
/// shift the running one's file away.
fn start_log_file(sink: &LogSink) {
    let Some(dir) = logfile::default_dir() else {
        return;
    };
    match logfile::open(&dir, logfile::KEEP) {
        Ok(file) => {
            let _ = sink.attach(file, logfile::MAX_BYTES);
            tracing::info!("{}", crate::cli::version_line());
        }
        Err(err) => tracing::warn!("no log file in {}: {err}", dir.display()),
    }
}

/// The app's log subscriber: `filter` as `RUST_LOG` says, then
/// [`no_wire_trace`] whatever it says, written to `writer` (in colour
/// when `ansi`) and to `file` (never in colour). The tests build theirs
/// here too.
fn subscriber<W, F>(
    filter: tracing_subscriber::EnvFilter,
    writer: W,
    ansi: bool,
    file: F,
) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    F: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    use tracing_subscriber::{fmt, layer::SubscriberExt as _};
    tracing_subscriber::registry()
        .with(filter)
        .with(no_wire_trace())
        .with(fmt::layer().with_writer(writer).with_ansi(ansi))
        .with(fmt::layer().with_writer(file).with_ansi(false))
}

/// Runs the app. Returns when the last window closes, or at once when
/// another instance took over.
pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(text) = crate::cli::answer(&args) {
        print!("{text}");
        return ExitCode::SUCCESS;
    }
    let log_file = LogSink::default();
    init_logging(log_file.clone());
    start(args, &log_file)
}

/// [`run`] past the flags that print and exit, with the log set up.
fn start(args: Vec<String>, log_file: &LogSink) -> ExitCode {
    let request = parse_args(args);
    // Before any thread starts: creating the platform takes the activation
    // token out of the environment (`remove_var`, sound only while this is
    // the sole thread). The zbus and socket threads come after it.
    // The icons are built in; `svg().path(..)` reads them from here.
    let application = gpui_platform::application().with_assets(crate::ui::icons::Assets);
    let (sink, events_rx) = event_channel();
    let primary = match become_primary(request, &sink) {
        Ok(primary) => primary,
        Err(code) => return code,
    };
    // After the instance check, so a launch that hands off never rotates
    // the running instance's log.
    start_log_file(log_file);
    tracing::info!(
        bus_name = primary.owns_bus_name(),
        socket = primary.serves_socket(),
        "running instance"
    );

    // Before anything opens the settings, library, caches or keyring.
    if !migrated() {
        return ExitCode::FAILURE;
    }

    let Ok(writer) = writer_lock() else {
        return ExitCode::FAILURE;
    };

    let store =
        SettingsStore::default_path().map_or_else(SettingsStore::memory, SettingsStore::load);

    let quit_work = QuitWork::default();
    let quitting: Rc<RefCell<Option<InstanceGuard>>> = Rc::default();
    let (work, kept) = (quit_work.clone(), Rc::clone(&quitting));
    application.run(move |cx: &mut App| {
        // The handoff must outlive the window: it owns the bus name.
        cx.set_global(InstanceGuard(primary, writer));
        cx.set_global(work);
        keep_the_instance_for_the_quit(kept, cx);
        cx.set_global(Prefs::new(store));
        // Opened on first use: the file and the keyring are read off the
        // UI thread by the screens that need them.
        cx.set_global(crate::feeds::FeedsService::open());
        prefs::apply(cx);
        install_theme(cx);
        cx.bind_keys(key_bindings());
        quit_on_ask(cx);

        // The portal answers in milliseconds, but may need starting first.
        let motion = cx
            .background_executor()
            .spawn(async { portal::read_motion_preference() });
        cx.spawn(async move |cx| {
            let preference = motion.await;
            cx.update(|cx| Prefs::set_system_motion(preference, cx));
        })
        .detach();

        let images = cx.new(|_| image_cache());
        // One cover downloader per app; it locks its cache folder.
        let covers = Covers::default_dir().map_or_else(
            || Covers::without(CoverMode::GeneratedNoCache),
            |dir| Covers::open(&dir, tracker::DEFAULT_IMAGE_HOSTS),
        );
        cx.set_global(covers);
        warm_thumbnails(&images, cx);
        let locked = cx.global::<InstanceGuard>().1.is_some();
        let config = services_config(Prefs::settings(cx), locked);
        let services = cx.new(|cx| Services::start(config, cx));
        if let Some(anime) = Prefs::settings(cx).library.anime_downloads_folder() {
            services.update(cx, |s, _| s.scan_anime_folder(anime));
        }
        start_downloads(&services, cx);
        start_playback(&services, cx);
        follow_play_settings(&services, cx);
        cx.set_global(crate::services::mpv::MpvProbe::system());
        let options = window_options(Prefs::settings(cx), cx);
        let playback = services.clone();
        let opening = cx.open_window(options, move |window, cx| {
            window.on_window_should_close(cx, |window, cx| {
                let geometry = geometry(window.window_bounds());
                Prefs::record(cx, |s| s.window = Some(geometry));
                shut_video(cx);
                true
            });
            attach_video(window, &playback, cx);
            cx.new(|cx| {
                follow_scale(&images, window, cx);
                AppRoot::new(images, services, window, cx)
            })
        });
        quit_with_the_window(cx);

        cx.spawn(async move |cx| {
            let window = match opening.await {
                Ok(window) => window,
                Err(err) => {
                    tracing::error!("cannot open the main window: {err:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            while let Ok(event) = events_rx.recv().await {
                let delivered = window.update(cx, |root, window, cx| {
                    root.handle_instance_event(event, window, cx);
                });
                if delivered.is_err() {
                    break;
                }
            }
        })
        .detach();
    });
    finish_quit(quitting.take(), &quit_work);
    ExitCode::SUCCESS
}

/// Becomes the running instance, or hands `request` to the one that is:
/// then `Err` with the code to exit with.
fn become_primary(
    request: Request,
    sink: &instance::EventSink,
) -> Result<instance::PrimaryInstance, ExitCode> {
    let config = InstanceConfig {
        app_id: product::APP_ID.to_owned(),
        bus: Bus::Session,
        runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    };
    let primary = match instance::start(&config, request, sink) {
        Ok(Startup::Primary(primary)) => primary,
        Ok(Startup::HandedOff) => return Err(ExitCode::SUCCESS),
        Err(err) => {
            eprintln!("{}: {err}", product::BINARY);
            return Err(ExitCode::FAILURE);
        }
    };
    Ok(primary)
}

/// On quit, takes the running instance's bus name and writer lock out of
/// the app into `kept`, for [`finish_quit`] to let go of in order.
fn keep_the_instance_for_the_quit(kept: Rc<RefCell<Option<InstanceGuard>>>, cx: &mut App) {
    cx.on_app_quit(move |cx| {
        if cx.has_global::<InstanceGuard>() {
            *kept.borrow_mut() = Some(cx.remove_global::<InstanceGuard>());
        }
        async {}
    })
    .detach();
}

/// The end of a quit, once the event loop is over and the window gone:
/// the bus name goes at once, so a launch now becomes the running
/// instance, while the writer lock stays until the work the quit started
/// is over or [`QUIT_WAIT`] passed; that launch waits for it
/// ([`LOCK_WAIT`]).
fn finish_quit(guard: Option<InstanceGuard>, work: &QuitWork) {
    let lock = guard.map(|InstanceGuard(instance, lock)| {
        drop(instance);
        lock
    });
    let late = work.wait(QUIT_WAIT);
    if !late.is_empty() {
        tracing::warn!(?late, "quitting before this work ended");
    }
    drop(lock);
}

/// Starts the download service on the folders the settings name.
fn start_downloads(services: &gpui::Entity<Services>, cx: &mut App) {
    let settings = Prefs::settings(cx);
    let library = &settings.library;
    let (Some(folder), Some(root)) = (library.downloads_folder(), library.engine_root()) else {
        return;
    };
    let folders = crate::services::DownloadFolders {
        downloads_folder: folder,
        engine_root: root,
        anime_downloads_folder: library.anime_downloads_folder(),
        anime_engine_root: library.anime_engine_root(),
        cache_root: crate::settings::stream_cache_root(),
        cache_cap: settings.stream_cache.cap_bytes(),
    };
    let network = settings.network.engine_settings();
    services.update(cx, |s, cx| s.start_downloads(folders, network, cx));
}

/// Looks for mpv and readies playback on it, and again from Settings →
/// Player each time it changes there: what mpv, hardware decoding, its
/// own configuration and the screenshot folder.
fn start_playback(services: &gpui::Entity<Services>, cx: &mut App) {
    let Some(setup) = player_setup(cx) else {
        tracing::warn!("no XDG_RUNTIME_DIR: episodes cannot be played");
        return;
    };
    services.update(cx, |s, _| s.start_playback(setup));
    let services = services.clone();
    cx.observe_global::<Prefs>(move |cx| {
        if let Some(setup) = player_setup(cx) {
            services.update(cx, |s, cx| {
                if s.start_playback(setup) {
                    cx.notify();
                }
            });
        }
    })
    .detach();
}

/// Quits when the last window closes, and drops the video subsurface
/// first, whichever way the app ends.
fn quit_with_the_window(cx: &mut App) {
    cx.on_app_quit(|cx| {
        shut_video(cx);
        async {}
    })
    .detach();
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            shut_video(cx);
            cx.quit();
        }
    })
    .detach();
}

/// Attaches the video subsurface to the main window (ADR 0035), and
/// makes the player again now that video can play in the window.
fn attach_video(window: &gpui::Window, services: &gpui::Entity<Services>, cx: &mut App) {
    let in_window = crate::in_window::InWindow::attach(window);
    if let Some(in_window) = &in_window {
        crate::in_window::keep_in_step(in_window.surface(), cx);
    }
    cx.set_global(crate::in_window::InWindowGlobal(in_window));
    if let Some(setup) = player_setup(cx) {
        services.update(cx, |s, cx| {
            if s.start_playback(setup) {
                cx.notify();
            }
        });
    }
}

/// Drops the video subsurface and its connection before GPUI's own
/// goes (ADR 0035's safety model). Video then plays in mpv's window.
fn shut_video(cx: &mut App) {
    if let Some(global) = cx.try_global::<crate::in_window::InWindowGlobal>()
        && let Some(in_window) = &global.0
    {
        in_window.surface().shutdown();
    }
}

/// Where the player runs, as Settings → Player says. Without a run
/// folder (`$XDG_RUNTIME_DIR`) mpv's control socket has nowhere private
/// to live, so nothing plays.
fn player_setup(cx: &App) -> Option<crate::services::PlayerSetup> {
    let runtime_dir = runtime_dir()?;
    let player = &Prefs::settings(cx).player;
    let screenshot_dir = player
        .screenshot_folder()
        .unwrap_or_else(|| runtime_dir.clone());
    Some(crate::services::PlayerSetup {
        mpv: player.mpv_path().map(PathBuf::from),
        runtime_dir,
        screenshot_dir,
        hwdec: player.hwdec,
        own_config: player.own_config,
        video: player.video,
        in_window: cx
            .try_global::<crate::in_window::InWindowGlobal>()
            .and_then(|g| g.0.clone()),
    })
}

/// The folder mpv's run folders go under: `$XDG_RUNTIME_DIR` on Unix,
/// the local application data (`%LOCALAPPDATA%`) on Windows, which only
/// this user can open.
fn runtime_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    return std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    #[cfg(windows)]
    return directories::BaseDirs::new().map(|d| d.data_local_dir().to_owned());
}

/// Hands playback what Settings → Player decides, now and after each
/// change of the settings.
fn follow_play_settings(services: &gpui::Entity<Services>, cx: &mut App) {
    let settings = Prefs::play_settings(cx);
    services.update(cx, |s, _| s.set_play_settings(settings));
    let services = services.clone();
    cx.observe_global::<Prefs>(move |cx| {
        let settings = Prefs::play_settings(cx);
        services.update(cx, |s, _| s.set_play_settings(settings));
    })
    .detach();
}

/// Sets the theme for the fonts installed on this machine.
fn install_theme(cx: &mut App) {
    let theme = Theme::for_installed(&cx.text_system().all_font_names());
    tracing::info!(
        "UI font: {}, titles: {}",
        theme.font_family,
        theme.display_family
    );
    cx.set_global(theme);
}

/// The app's image cache: lanes sized to this machine, and downloads on
/// threads of their own so they never hold GPUI's background threads.
fn image_cache() -> ImageCache {
    ImageCache::with_lanes(DEFAULT_BUDGET, Lanes::for_machine()).with_download_threads()
}

/// Gives placeholders their thumbnail's colour, and opens the folder of
/// thumbnails now, off the UI thread, so the first covers asked for do
/// not wait for it to be listed.
fn warm_thumbnails(images: &gpui::Entity<ImageCache>, cx: &mut App) {
    let Some(fetch) = Covers::get(cx) else {
        return;
    };
    let tones = std::sync::Arc::clone(&fetch);
    images.update(cx, |c, _| {
        c.set_tones(std::sync::Arc::new(move |key| tones.tone(key)));
    });
    cx.background_executor()
        .spawn(async move {
            fetch.thumbs();
        })
        .detach();
}

/// Sizes artwork for the screen the window is on, now and whenever it
/// moves to another: the scale changes along with the bounds.
fn follow_scale<T: 'static>(
    images: &gpui::Entity<ImageCache>,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<T>,
) {
    images.update(cx, |c, _| c.set_scale(window.scale_factor()));
    let images = images.clone();
    cx.observe_window_bounds(window, move |_, window, cx| {
        let scale = window.scale_factor();
        images.update(cx, |c, _| c.set_scale(scale));
    })
    .detach();
}

/// How long a launch waits for the writer lock: a copy that is quitting
/// gives up its bus name before its lock, which it keeps until the work
/// its quit started is over, at most [`QUIT_WAIT`] ([`finish_quit`]); a
/// launch right then finds the lock still held for that long.
const LOCK_WAIT: std::time::Duration = QUIT_WAIT.saturating_add(std::time::Duration::from_secs(1));

/// The pause between tries for the writer lock.
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Moves the data of the former name (ADR 0036). Only the primary
/// instance runs it. `false` when the app must not start: the message is
/// on the terminal and in the log.
#[cfg(unix)]
fn migrated() -> bool {
    match crate::migrate::at_start() {
        crate::migrate::Start::Continue => true,
        crate::migrate::Start::Refuse(why) => {
            tracing::error!("{why}");
            eprintln!("{}: {why}", product::BINARY);
            false
        }
    }
}

/// Nothing to move on Windows: there was never a Teno there.
#[cfg(not(unix))]
fn migrated() -> bool {
    true
}

/// Takes the library's writer lock: one writer at a time. The instance
/// check normally hands a second launch over; when it could not (no bus
/// and no runtime directory, or a broken socket), the lock still keeps a
/// second copy from writing the database. That copy stops and says why:
/// the check found no instance to hand the request to.
fn writer_lock() -> Result<Option<storage::WriterLock>, ()> {
    lock_or_refuse(storage::WriterLock::acquire_default, LOCK_WAIT, LOCK_RETRY).map_err(|err| {
        tracing::error!("{err}");
        eprintln!("{}: {err}", product::BINARY);
    })
}

/// Tries `acquire` while another copy holds the lock, for up to `wait`.
/// `Err` with the last [`storage::Error::InUse`] when it is still held:
/// this copy must not start. `Ok(None)` when the lock cannot be taken for
/// another reason: the app then runs without the library database rather
/// than write it unlocked.
fn lock_or_refuse(
    mut acquire: impl FnMut() -> storage::Result<storage::WriterLock>,
    wait: std::time::Duration,
    retry: std::time::Duration,
) -> Result<Option<storage::WriterLock>, storage::Error> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match acquire() {
            Ok(lock) => return Ok(Some(lock)),
            Err(err @ storage::Error::InUse { .. }) => {
                if std::time::Instant::now() >= deadline {
                    return Err(err);
                }
                std::thread::sleep(retry);
            }
            Err(err) => {
                tracing::error!("cannot take the library lock, the library is unavailable: {err}");
                return Ok(None);
            }
        }
    }
}

/// Opens the library database with `open`, only for the holder of the
/// writer lock.
fn library_store(
    locked: bool,
    open: impl FnOnce() -> storage::Result<storage::Store>,
) -> Option<storage::Store> {
    if !locked {
        return None;
    }
    open()
        .inspect_err(|err| tracing::error!("the library database cannot be opened: {err}"))
        .ok()
}

/// The real store, tracker adapter and keyring. The tracker is the one
/// place the app picks an adapter; without a data directory for list
/// backups there is no tracker, so no list edit can skip its backup.
fn services_config(settings: &Settings, locked: bool) -> services::Config {
    let store = library_store(locked, storage::Store::open_default);
    let backup_dir = tracker::backup::default_dir();
    let tracker = backup_dir.as_ref().map(|_| tracker::default_client());
    services::Config {
        store,
        tokens: Box::new(LazyKeyring::new(tracker::DEFAULT_ID)),
        tracker,
        folders: settings.library.folders.clone(),
        backup_dir: backup_dir.unwrap_or_default(),
        debounce: services::worker::DEBOUNCE,
    }
}

/// Ctrl-Q, SIGTERM and SIGINT quit.
fn quit_on_ask(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| quit(cx));
    quit_on_signals(cx);
}

/// SIGTERM and SIGINT quit as Ctrl-Q does (`quit`): the player and
/// its helper's process group are stopped and the video subsurface shut
/// down by the app's quit handlers, then the process exits. Without
/// this, a signal ended the process at once, and the helper lived on
/// until it saw its pipe close. A second signal while quitting exits
/// at once.
///
/// The signals reach GPUI's loop through `async-signal`'s self-pipe.
/// Rejected: `signal-hook`, a new dependency for the same pipe; a
/// handler of our own, which needs `unsafe` code the app crate forbids.
pub fn quit_on_signals(cx: &mut App) {
    use async_signal::{Signal, Signals};
    use futures_lite::StreamExt as _;
    let mut signals = match Signals::new([Signal::Term, Signal::Int]) {
        Ok(signals) => signals,
        Err(err) => {
            tracing::warn!("cannot catch SIGTERM and SIGINT: {err}");
            return;
        }
    };
    cx.spawn(async move |cx| {
        if let Some(Ok(signal)) = signals.next().await {
            tracing::info!("quitting on {signal:?}");
            cx.update(quit);
            if signals.next().await.is_some() {
                std::process::exit(1);
            }
        }
    })
    .detach();
}

/// Saves the window geometry, then quits. Quitting skips the close handler,
/// so the geometry is saved here.
///
/// The action is dispatched from inside the window, which GPUI holds while
/// it runs: `window.update` would fail there, so the work waits until the
/// window is free again.
fn quit(cx: &mut App) {
    cx.defer(|cx| {
        for window in cx.windows() {
            let saved = window.update(cx, |_, window, cx| {
                let geometry = geometry(window.window_bounds());
                Prefs::record(cx, |s| s.window = Some(geometry));
            });
            if let Err(err) = saved {
                tracing::warn!("cannot save the window geometry: {err:#}");
            }
        }
        cx.quit();
    });
}

/// How many instance events may wait for the UI. Each launch sends one,
/// so a full queue means something floods the instance; the rest are
/// dropped rather than held in memory.
const EVENT_QUEUE: usize = 32;

/// The sink the bus and socket threads call, and the UI's end of it.
fn event_channel() -> (instance::EventSink, async_channel::Receiver<InstanceEvent>) {
    let (events_tx, events_rx) = async_channel::bounded::<InstanceEvent>(EVENT_QUEUE);
    let sink: instance::EventSink = Arc::new(move |event| {
        if events_tx.try_send(event).is_err() {
            tracing::warn!("too many launches waiting: one was dropped");
        }
    });
    (sink, events_rx)
}

/// Keeps the running instance's bus name and socket, and the library's
/// writer lock, for the app's lifetime.
struct InstanceGuard(
    #[allow(dead_code)] instance::PrimaryInstance,
    Option<storage::WriterLock>,
);

impl gpui::Global for InstanceGuard {}

/// The main window's options: restored geometry, the frame pacing setting
/// and the app id that matches the desktop entry.
fn window_options(settings: &Settings, cx: &App) -> WindowOptions {
    let defaults = WindowOptions::default();
    let bounds = settings.window().map_or_else(
        || {
            WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)),
                cx,
            ))
        },
        |g| {
            let displays: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
            let bounds = restored_bounds(&g, &displays)
                .unwrap_or_else(|| Bounds::centered(None, size(px(g.width), px(g.height)), cx));
            if g.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }
        },
    );
    WindowOptions {
        window_bounds: Some(bounds),
        titlebar: Some(TitlebarOptions {
            title: Some(cx.t("window-title")),
            ..Default::default()
        }),
        app_id: Some(product::APP_ID.to_owned()),
        window_min_size: Some(size(
            px(crate::ui::layout::MIN_WINDOW.0),
            px(crate::ui::layout::MIN_WINDOW.1),
        )),
        inactive_frame_interval: settings.inactive_frame_interval(defaults.inactive_frame_interval),
        ..defaults
    }
}

/// The least of a restored window that must be on a display: enough of the
/// title bar to grab it.
const MIN_VISIBLE: (f32, f32) = (64.0, 32.0);

/// The saved bounds, if enough of them is on one of today's displays.
/// `None` when a display was unplugged or the file holds a position no
/// display has (X11 also wraps coordinates past 32767): the window then
/// opens centred, at the saved size.
fn restored_bounds(g: &WindowGeometry, displays: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
    let bounds = Bounds::new(point(px(g.x), px(g.y)), size(px(g.width), px(g.height)));
    displays
        .iter()
        .any(|display| {
            let seen = display.intersect(&bounds).size;
            seen.width >= px(MIN_VISIBLE.0) && seen.height >= px(MIN_VISIBLE.1)
        })
        .then_some(bounds)
}

fn geometry(bounds: WindowBounds) -> WindowGeometry {
    let (b, maximized) = match bounds {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
    };
    WindowGeometry {
        x: b.origin.x.as_f32(),
        y: b.origin.y.as_f32(),
        width: b.size.width.as_f32(),
        height: b.size.height.as_f32(),
        maximized,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_wire_traces_never_reach_the_log() {
        let log = capture(|| {
            tracing::trace!(target: "ureq_proto::util", "FICTIONAL-wire-bytes");
            tracing::trace!(target: "ureq::run", "FICTIONAL-wire-query");
            tracing::trace!(target: "ureq", "FICTIONAL-wire-root");
            tracing::debug!(target: "ureq::run", "redacted request line");
            tracing::trace!(target: "ureq_other::x", "another crate");
            tracing::trace!(target: "app::x", "our own trace");
            macro_rules! wire {
                ($($target:literal),*) => {$(
                    tracing::trace!(target: $target, "FICTIONAL-engine-wire");
                    tracing::debug!(target: $target, "engine stack debug");
                )*};
            }
            wire!(
                "reqwest::connect",
                "hyper",
                "hyper_util::client",
                "h2::codec",
                "rustls::conn"
            );
            tracing::trace!(target: "hyperlocal", "a crate named alike");
        });
        assert!(!log.contains("FICTIONAL"), "{log}");
        for kept in [
            "redacted request line",
            "another crate",
            "our own trace",
            "engine stack debug",
            "a crate named alike",
        ] {
            assert!(log.contains(kept), "{kept}: {log}");
        }
    }

    #[test]
    fn the_engine_never_reaches_the_log_at_any_level() {
        macro_rules! every_level {
            ($($target:literal),*) => {{
                $(
                    tracing::error!(target: $target, "FICTIONAL Example Manga v01.cbz");
                    tracing::warn!(target: $target, "FICTIONAL warning");
                    tracing::info!(target: $target, "FICTIONAL info");
                    tracing::debug!(target: $target, "FICTIONAL https://tracker.example.test/a?key=1");
                    tracing::trace!(target: $target, "FICTIONAL trace");
                )*
                [$($target),*]
            }};
        }
        let mut tried = Vec::new();
        let log = capture(|| {
            tried.extend(every_level!(
                "librqbit",
                "librqbit_core",
                "librqbit_dht",
                "librqbit_tracker_comms",
                "librqbit_peer_protocol",
                "librqbit_utp",
                "librqbit_upnp",
                "librqbit_lsd",
                "librqbit_dualstack_sockets",
                "librqbit_bencode",
                "librqbit_buffers",
                "librqbit::session",
                "librqbit::torrent_state::live",
                "librqbit_future_crate::x"
            ));
            tracing::error!(target: "librqbitish", "a crate named alike");
            tracing::error!(target: "app::services::downloads", "our own error");
        });
        for target in ENGINE_TARGETS {
            assert!(tried.contains(&target), "{target} is tested");
        }
        assert!(!log.contains("FICTIONAL"), "{log}");
        for kept in ["a crate named alike", "our own error"] {
            assert!(log.contains(kept), "{kept}: {log}");
        }
    }

    /// What [`init_logging`]'s subscriber, with `RUST_LOG` asking for
    /// everything and for the engine and its HTTP stack by name, writes
    /// while `f` runs.
    fn capture(f: impl FnOnce()) -> String {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (stderr, file) = (Sink::default(), Sink::default());
        let (to_stderr, to_file) = (stderr.clone(), file.clone());
        let subscriber = subscriber(
            tracing_subscriber::EnvFilter::new("trace,librqbit=trace,reqwest=trace,ureq=trace"),
            move || to_stderr.clone(),
            true,
            move || to_file.clone(),
        );
        tracing::subscriber::with_default(subscriber, f);
        let text = |sink: &Sink| String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let (stderr, file) = (text(&stderr), text(&file));
        assert!(
            !file.contains('\x1b'),
            "the file is never in colour: {file:?}"
        );
        // Each side reads the clock itself: compare the lines without it.
        let untimed = |text: &str| -> Vec<String> {
            text.lines()
                .map(|l| l.split_once(' ').map_or(l, |(_, rest)| rest).to_owned())
                .collect()
        };
        assert_eq!(
            untimed(&strip_ansi(&stderr)),
            untimed(&file),
            "the file gets the lines stderr gets"
        );
        file
    }

    /// `text` without its ANSI escape sequences (`ESC [ ... letter`).
    fn strip_ansi(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn the_log_file_gets_the_app_lines_in_plain_text() {
        let log = capture(|| tracing::info!(target: "app::x", "FICTIONAL-line"));
        assert!(log.contains("FICTIONAL-line"), "{log}");
    }

    #[test]
    fn a_held_writer_lock_refuses_the_launch_after_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.sqlite3");
        let held = storage::WriterLock::acquire(&db).unwrap();
        let wait = std::time::Duration::from_millis(60);
        let started = std::time::Instant::now();
        let got = lock_or_refuse(
            || storage::WriterLock::acquire(&db),
            wait,
            std::time::Duration::from_millis(5),
        );
        assert!(matches!(got, Err(storage::Error::InUse { .. })), "{got:?}");
        assert!(started.elapsed() >= wait, "it waited first");
        drop(held);
    }

    #[test]
    fn a_writer_lock_let_go_while_waiting_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("library.sqlite3");
        let held = storage::WriterLock::acquire(&db).unwrap();
        let quitting = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            drop(held);
        });
        let got = lock_or_refuse(
            || storage::WriterLock::acquire(&db),
            std::time::Duration::from_secs(2),
            std::time::Duration::from_millis(5),
        );
        quitting.join().unwrap();
        assert!(matches!(got, Ok(Some(_))), "{got:?}");
    }

    #[test]
    fn a_lock_that_cannot_be_made_runs_without_the_library() {
        let got = lock_or_refuse(
            || Err(storage::Error::NoDataDir),
            std::time::Duration::from_secs(2),
            std::time::Duration::from_millis(5),
        );
        assert!(matches!(got, Ok(None)), "{got:?}");
        let opened = std::cell::Cell::new(false);
        let store = library_store(false, || {
            opened.set(true);
            Err(storage::Error::NoDataDir)
        });
        assert!(store.is_none());
        assert!(!opened.get(), "never opened without the lock");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite3");
        assert!(library_store(true, || storage::Store::open(&path)).is_some());
    }

    /// The app picks its adapter through the tracker crate's neutral
    /// constructor; no source file names an adapter module.
    #[test]
    fn the_app_names_no_tracker_adapter() {
        let adapter = format!("tracker::{}", tracker::DEFAULT_ID);
        let mut dirs = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !text.contains(&adapter),
                        "{} names an adapter",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn arguments_become_links_and_the_service_flag_is_ignored() {
        let request = parse_args(
            ["--gapplication-service", "--weird", "x://y"]
                .into_iter()
                .map(String::from),
        );
        assert_eq!(request.uris, ["x://y"]);
    }

    struct Empty;

    impl gpui::Render for Empty {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::Empty
        }
    }

    #[gpui::test]
    fn the_quit_shortcut_saves_the_window_geometry(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Prefs::new(SettingsStore::memory()));
            cx.bind_keys(key_bindings());
            cx.on_action(|_: &Quit, cx| quit(cx));
        });
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        cx.simulate_keystrokes("ctrl-q");
        cx.run_until_parked();
        let saved = cx.update(|_, cx| Prefs::settings(cx).window);
        assert!(saved.is_some(), "the geometry was not saved");
    }

    #[test]
    fn instance_events_wait_in_a_bounded_queue() {
        let (sink, events) = event_channel();
        for _ in 0..EVENT_QUEUE * 4 {
            sink(InstanceEvent::Activate {
                activation_token: None,
            });
        }
        assert_eq!(events.len(), EVENT_QUEUE);
    }

    #[test]
    fn a_saved_position_off_every_display_is_dropped() {
        let screens = [
            Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0))),
            Bounds::new(point(px(1920.0), px(0.0)), size(px(2560.0), px(1440.0))),
        ];
        let at = |x, y| WindowGeometry {
            x,
            y,
            width: 800.0,
            height: 600.0,
            maximized: false,
        };
        // On the second screen, and hanging off the first one's left edge
        // with its title bar still in reach: kept.
        assert!(restored_bounds(&at(3000.0, 200.0), &screens).is_some());
        assert!(restored_bounds(&at(-700.0, 100.0), &screens).is_some());
        // Where an unplugged third screen was, past the X11 range, or
        // with only a sliver left: dropped.
        assert!(restored_bounds(&at(5000.0, 0.0), &screens).is_none());
        assert!(restored_bounds(&at(40_000.0, 40_000.0), &screens).is_none());
        assert!(restored_bounds(&at(-780.0, 100.0), &screens).is_none());
        assert!(restored_bounds(&at(0.0, 0.0), &[]).is_none());
    }

    #[test]
    fn window_geometry_round_trips() {
        let b = Bounds::new(point(px(5.0), px(6.0)), size(px(700.0), px(500.0)));
        let g = geometry(WindowBounds::Maximized(b));
        assert!(g.maximized);
        assert_eq!((g.x, g.y, g.width, g.height), (5.0, 6.0, 700.0, 500.0));
    }
}
