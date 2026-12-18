// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Start-up: single instance, settings, globals, key bindings and the main
//! window.

use std::{path::PathBuf, process::ExitCode, sync::Arc};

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
    images::{DEFAULT_BUDGET, ImageCache},
    prefs::{self, Prefs},
    services::{
        self, Services,
        covers::{CoverMode, Covers},
        session::LazyKeyring,
    },
    settings::{Settings, SettingsStore, WindowGeometry},
    theme::{FONT_PREFERENCE, Theme, pick_font},
    ui::{palette::TogglePalette, reading::CloseReading, root::AppRoot},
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
        KeyBinding::new("ctrl-,", ShowSettings, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("escape", CloseReading, None),
    ];
    bindings.extend(crate::reader_view::key_bindings());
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

/// Runs the app. Returns when the last window closes, or at once when
/// another instance took over.
pub fn run() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,app=info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();

    let request = parse_args(std::env::args().skip(1));
    // Before any thread starts: creating the platform takes the activation
    // token out of the environment (`remove_var`, sound only while this is
    // the sole thread). The zbus and socket threads come after it.
    let application = gpui_platform::application();
    let (sink, events_rx) = event_channel();
    let config = InstanceConfig {
        app_id: product::APP_ID.to_owned(),
        bus: Bus::Session,
        runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    };
    let primary = match instance::start(&config, request, &sink) {
        Ok(Startup::Primary(primary)) => primary,
        Ok(Startup::HandedOff) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}: {err}", product::BINARY);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(
        bus_name = primary.owns_bus_name(),
        socket = primary.serves_socket(),
        "running instance"
    );

    let Ok(writer) = writer_lock() else {
        return ExitCode::FAILURE;
    };

    let store =
        SettingsStore::default_path().map_or_else(SettingsStore::memory, SettingsStore::load);

    application.run(move |cx: &mut App| {
        // The handoff must outlive the window: it owns the bus name.
        cx.set_global(InstanceGuard(primary, writer));
        cx.set_global(Prefs::new(store));
        prefs::apply(cx);
        let font = pick_font(FONT_PREFERENCE, &cx.text_system().all_font_names());
        tracing::info!("UI font: {font}");
        cx.set_global(Theme::shelf_dark(font));
        cx.bind_keys(key_bindings());
        cx.on_action(|_: &Quit, cx| quit(cx));

        // The portal answers in milliseconds, but may need starting first.
        let motion = cx
            .background_executor()
            .spawn(async { portal::read_motion_preference() });
        cx.spawn(async move |cx| {
            let preference = motion.await;
            cx.update(|cx| Prefs::set_system_motion(preference, cx));
        })
        .detach();

        let images = cx.new(|_| ImageCache::new(DEFAULT_BUDGET));
        // One cover downloader per app; it locks its cache folder.
        let covers = Covers::default_dir().map_or_else(
            || Covers::without(CoverMode::GeneratedNoCache),
            |dir| Covers::open(&dir, tracker::DEFAULT_IMAGE_HOSTS),
        );
        cx.set_global(covers);
        let locked = cx.global::<InstanceGuard>().1.is_some();
        let config = services_config(Prefs::settings(cx), locked);
        let services = cx.new(|cx| Services::start(config, cx));
        let options = window_options(Prefs::settings(cx), cx);
        let opening = cx.open_window(options, |window, cx| {
            window.on_window_should_close(cx, |window, cx| {
                let geometry = geometry(window.window_bounds());
                Prefs::record(cx, |s| s.window = Some(geometry));
                true
            });
            cx.new(|cx| AppRoot::new(images, services, window, cx))
        });
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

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
    ExitCode::SUCCESS
}

/// Takes the library's writer lock: one writer at a time. The instance
/// check normally hands a second launch over; when it could not (no bus
/// and no runtime directory, or a broken socket), the lock still keeps a
/// second copy from writing the database. That copy stops and says why:
/// the check found no instance to hand the request to. `Ok(None)` when
/// the lock cannot be taken for another reason; the app then runs
/// without the library database rather than write it unlocked.
fn writer_lock() -> Result<Option<storage::WriterLock>, ()> {
    match storage::WriterLock::acquire_default() {
        Ok(lock) => Ok(Some(lock)),
        Err(err @ storage::Error::InUse { .. }) => {
            tracing::error!("{err}");
            eprintln!("{}: {err}", product::BINARY);
            Err(())
        }
        Err(err) => {
            tracing::error!("cannot take the library lock, the library is unavailable: {err}");
            Ok(None)
        }
    }
}

/// The real store, tracker adapter and keyring. The tracker is the one
/// place the app picks an adapter; without a data directory for list
/// backups there is no tracker, so no list edit can skip its backup.
fn services_config(settings: &Settings, locked: bool) -> services::Config {
    // Only the holder of the writer lock opens the database.
    let store = match locked.then(storage::Store::open_default) {
        Some(Ok(store)) => Some(store),
        Some(Err(err)) => {
            tracing::error!("the library database cannot be opened: {err}");
            None
        }
        None => None,
    };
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
