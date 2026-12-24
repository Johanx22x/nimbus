// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Downloads screen on the download service with the in-memory
//! engine and a temporary database, or on rows made here. Fictional
//! names only; no network, no real window.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Mutex;

use domain::download::{Download, InfoHash};
use domain::library::MediaKind;
use domain::time::Timestamp;
use gpui::{Bounds, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, size};
use torrent::Failure;

use super::*;
use crate::{
    prefs::Prefs,
    services::downloads::{
        DownloadError, DownloadService,
        tests::{Fixture, complete_download, seeding_download},
    },
    settings::SettingsStore,
    ui::with_focus_keys,
};

/// The download service, each call written down before it is passed on;
/// or rows of its own, with no service behind them.
struct Counting {
    service: Option<Arc<DownloadService>>,
    rows: Mutex<Vec<DownloadRow>>,
    folder: Option<PathBuf>,
    calls: Mutex<Vec<String>>,
    reads: std::sync::atomic::AtomicUsize,
    /// Strays to report with no service behind.
    strays: std::sync::atomic::AtomicUsize,
    /// Episodes to report with no service behind.
    episodes: Mutex<HashMap<DownloadId, Episodes>>,
}

impl Counting {
    fn over(service: &Arc<DownloadService>) -> Arc<Self> {
        Arc::new(Self {
            service: Some(Arc::clone(service)),
            rows: Mutex::default(),
            folder: None,
            calls: Mutex::default(),
            reads: std::sync::atomic::AtomicUsize::default(),
            strays: std::sync::atomic::AtomicUsize::default(),
            episodes: Mutex::default(),
        })
    }

    fn of_rows(rows: Vec<DownloadRow>, folder: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            service: None,
            rows: Mutex::new(rows),
            folder,
            calls: Mutex::default(),
            reads: std::sync::atomic::AtomicUsize::default(),
            strays: std::sync::atomic::AtomicUsize::default(),
            episodes: Mutex::default(),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn call(
        &self,
        what: String,
        f: impl FnOnce(&DownloadService) -> Result<(), DownloadError>,
    ) -> Result<(), DownloadError> {
        self.calls.lock().unwrap().push(what);
        self.service.as_deref().map_or(Ok(()), f)
    }
}

impl DownloadControl for Counting {
    fn rows(&self) -> Vec<DownloadRow> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.service
            .as_ref()
            .map_or_else(|| self.rows.lock().unwrap().clone(), |s| s.rows())
    }

    fn engine_failed(&self) -> bool {
        false
    }

    fn strays(&self) -> usize {
        self.service.as_ref().map_or_else(
            || self.strays.load(std::sync::atomic::Ordering::SeqCst),
            |s| s.strays().len(),
        )
    }

    fn pause(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("pause {id}"), |s| s.pause(id))
    }

    fn resume(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("resume {id}"), |s| s.resume(id))
    }

    fn stop_seeding(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("stop seeding {id}"), |s| s.stop_seeding(id))
    }

    fn retry_placement(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("retry {id}"), |s| s.retry_placement(id))
    }

    fn remove(&self, id: DownloadId, delete: bool) -> Result<(), DownloadError> {
        self.call(format!("remove {id} {delete}"), |s| s.remove(id, delete))
    }

    fn keep_link(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("keep link {id}"), |s| s.keep_link(id))
    }

    fn settle_link(&self, id: DownloadId, choice: LinkChoice) -> Result<(), DownloadError> {
        self.call(format!("settle link {id} {choice:?}"), |s| {
            s.settle_link(id, choice)
        })
    }

    fn library_folder(&self, id: DownloadId) -> Result<Option<PathBuf>, DownloadError> {
        self.calls.lock().unwrap().push(format!("folder {id}"));
        match &self.service {
            Some(s) => s.library_folder(id),
            None => Ok(self.folder.clone()),
        }
    }

    fn episodes(&self, id: DownloadId) -> Result<Episodes, DownloadError> {
        match &self.service {
            Some(s) => s.episodes(id),
            None => Ok(self
                .episodes
                .lock()
                .unwrap()
                .get(&id)
                .cloned()
                .unwrap_or_default()),
        }
    }

    fn promote(&self, id: DownloadId) -> Result<(), DownloadError> {
        self.call(format!("keep {id}"), |s| s.promote(id))
    }
}

/// The window's root, as the app's: it holds focus when no control does,
/// and takes Tab.
struct Host {
    view: Entity<DownloadsView>,
    focus: FocusHandle,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        with_focus_keys(div().track_focus(&self.focus))
            .size_full()
            .child(self.view.clone())
    }
}

struct Screen<'a> {
    view: Entity<DownloadsView>,
    services: Entity<Services>,
    control: Arc<Counting>,
    went: std::rc::Rc<RefCell<Vec<Route>>>,
    cx: &'a mut VisualTestContext,
}

fn globals(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
        cx.bind_keys(crate::shell::key_bindings());
    });
}

fn open(control: Arc<Counting>, width: f32, cx: &mut TestAppContext) -> Screen<'_> {
    globals(cx);
    let went: std::rc::Rc<RefCell<Vec<Route>>> = std::rc::Rc::default();
    let seen = went.clone();
    let given = Arc::clone(&control) as Arc<dyn DownloadControl>;
    let (host, cx) = cx.add_window_view(move |window, cx| {
        let services = cx.new(|_| Services::detached());
        let view = cx.new(|cx| DownloadsView::with_control(services, given, cx));
        cx.subscribe(&view, move |_, _, Navigate(route), _| {
            seen.borrow_mut().push(*route);
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Host { view, focus }
    });
    cx.simulate_resize(size(px(width), px(900.0)));
    let view = host.read_with(cx, |h, _| h.view.clone());
    let services = view.read_with(cx, |v, _| v.services.clone());
    view.update(cx, |v, cx| v.set_visible(true, cx));
    cx.run_until_parked();
    Screen {
        view,
        services,
        control,
        went,
        cx,
    }
}

/// Selectors made at run time, for the window's lookup.
fn leak(selector: String) -> &'static str {
    Box::leak(selector.into_boxed_str())
}

fn sel(what: &str, id: DownloadId) -> &'static str {
    leak(format!("download-{what}-{}", id.raw()))
}

impl Screen<'_> {
    fn drawn(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(selector)
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.drawn(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
    }

    /// A click, without waiting for what it starts.
    fn click_now(&mut self, selector: &'static str) {
        let at = self.bounds(selector).center();
        self.cx.simulate_mouse_move(at, None, Modifiers::none());
        self.cx.simulate_click(at, Modifiers::none());
    }

    fn click(&mut self, selector: &'static str) {
        self.click_now(selector);
        self.cx.run_until_parked();
    }

    fn press(&mut self, key: &'static str) {
        self.cx.simulate_keystrokes(key);
        self.cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
        self.cx.run_until_parked();
    }

    /// The services say something changed, as the downloads' numbers do.
    fn changed(&mut self) {
        self.services
            .update(self.cx, |_, cx| cx.emit(Changed::Status));
        self.cx.run_until_parked();
    }

    fn frames(&mut self) -> usize {
        self.view.read_with(self.cx, |v, _| v.frames())
    }

    fn item(&mut self, id: DownloadId) -> Item {
        self.view.read_with(self.cx, |v, _| {
            v.items()
                .iter()
                .find(|i| i.id == id)
                .cloned()
                .expect("listed")
        })
    }

    fn calls(&self) -> Vec<String> {
        self.control.calls()
    }

    /// Whether the row control `control` has focus.
    fn on_row(&mut self, control: Control) -> bool {
        let handle = self
            .view
            .read_with(self.cx, |v, _| v.controls.get(&control).cloned());
        handle.is_some_and(|h| self.cx.update(|window, _| h.is_focused(window)))
    }

    /// Which control of the open dialog has focus: "check", "cancel" or
    /// "confirm".
    fn in_dialog(&mut self) -> Option<&'static str> {
        let dialog = self.view.read_with(self.cx, |v, _| v.dialog().cloned())?;
        let handles = dialog.read_with(self.cx, |d, _| {
            [
                ("check", d.check.clone()),
                ("cancel", d.cancel.clone()),
                ("confirm", d.confirm.clone()),
            ]
        });
        self.cx.update(|window, _| {
            handles
                .into_iter()
                .find(|(_, h)| h.is_focused(window))
                .map(|(name, _)| name)
        })
    }
}

/// The fixture with one download in each state, and their ids.
struct States {
    fx: Fixture,
    downloading: DownloadId,
    paused: DownloadId,
    held: DownloadId,
    seeding: DownloadId,
    done: DownloadId,
    failed: DownloadId,
}

fn states() -> States {
    let (fx, seeding) = seeding_download(Fixture::new(), 10);
    let (fx, done) = seeding_download(fx, 11);
    let s = &fx.service;
    s.stop_seeding(done).unwrap();
    let downloading = fx.start(12);
    let engine = fx.launcher.engine();
    let hash = fx.hash(downloading);
    engine.set_have(hash, 16 * 1024).unwrap();
    engine.set_rates(hash, 2_000_000, 50_000).unwrap();
    let paused = fx.start(13);
    s.pause(paused).unwrap();
    let held = complete_download(&fx, 14);
    s.hold(held, FailureReason::NoSpaceToPlace);
    let failed = fx.start(15);
    engine
        .fail(fx.hash(failed), Failure::FolderMissing)
        .unwrap();
    s.pump_now();
    States {
        fx,
        downloading,
        paused,
        held,
        seeding,
        done,
        failed,
    }
}

#[gpui::test]
fn each_state_has_its_words_numbers_and_buttons(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let item = s.item(st.downloading);
    assert_eq!(item.group, Group::Active);
    assert_eq!(
        item.title.as_ref(),
        "Example Manga",
        "the stored work title"
    );
    assert_eq!(item.release.as_ref(), "Example Manga v01-02");
    assert!(item.progress > 0.0 && item.progress < 1.0);
    assert_eq!(item.acts(), [Act::Pause, Act::Remove]);
    assert_eq!(s.item(st.paused).acts(), [Act::Resume, Act::Remove]);
    let held = s.item(st.held);
    assert_eq!(held.group, Group::Attention);
    assert_eq!(held.note, Some(Note::Held(FailureReason::NoSpaceToPlace)));
    assert_eq!(held.acts(), [Act::Retry, Act::Remove]);
    let seeding = s.item(st.seeding);
    assert_eq!(seeding.group, Group::Seeding);
    assert_eq!(
        seeding.acts(),
        [Act::StopSeeding, Act::OpenFolder, Act::Remove]
    );
    assert_eq!(s.item(st.done).acts(), [Act::OpenFolder, Act::Remove]);
    let failed = s.item(st.failed);
    assert_eq!(
        failed.note,
        Some(Note::Failed(FailureReason::FolderMissing))
    );
    assert_eq!(failed.acts(), [Act::Remove]);
    // Attention first, then active, seeding and done.
    let groups: Vec<Group> = s
        .view
        .read_with(s.cx, |v, _| v.shown().iter().map(|i| i.group).collect());
    assert!(groups.is_sorted(), "{groups:?}");
    for (id, act) in [
        (st.downloading, "pause"),
        (st.paused, "resume"),
        (st.held, "retry"),
        (st.seeding, "stop-seeding"),
        (st.done, "open-folder"),
        (st.failed, "remove"),
    ] {
        assert!(s.drawn(sel(act, id)).is_some(), "{act} on {id}");
        assert!(s.drawn(sel("state", id)).is_some());
        assert!(s.drawn(sel("info", id)).is_some());
    }
    assert!(s.drawn(sel("pause", st.paused)).is_none());
    assert!(s.drawn("downloads-totals").is_some(), "rates while it runs");
}

#[gpui::test]
fn numbers_and_reasons_are_said_in_our_words(cx: &mut TestAppContext) {
    let st = states();
    let s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let text = |id: DownloadId, s: &mut Screen<'_>| {
        let item = s.item(id);
        s.cx.update(|_, cx| {
            numbers(&item, cx)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        })
    };
    let mut s = s;
    let downloading = text(st.downloading, &mut s);
    assert!(downloading[0].ends_with('%'), "{downloading:?}");
    assert!(
        downloading.iter().any(|t| t == "↓ 2.0 MB/s"),
        "{downloading:?}"
    );
    assert!(
        downloading.iter().any(|t| t == "↑ 50 KB/s"),
        "{downloading:?}"
    );
    assert!(downloading.iter().any(|t| t.ends_with("min left")));
    let paused = text(st.paused, &mut s);
    assert!(
        !paused.iter().any(|t| t.starts_with('↓')),
        "no rates while paused: {paused:?}"
    );
    let seeding = text(st.seeding, &mut s);
    assert!(
        seeding.iter().any(|t| t == "Ratio 0.00 of 1.00"),
        "{seeding:?}"
    );
    assert!(seeding.iter().any(|t| t == "0 h of 72 h"), "{seeding:?}");
    // A private torrent has no ratio limit by default, and says why.
    let mut private = s.item(st.seeding);
    let live = private.live.as_mut().expect("seeding live");
    live.private = true;
    live.ratio_waived = true;
    live.seed_limits = live.seed_limits.default_for(true);
    let private = s.cx.update(|_, cx| {
        numbers(&private, cx)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    });
    assert!(
        private
            .iter()
            .any(|t| t == "Ratio 0.00, no limit: private torrent"),
        "{private:?}"
    );
    assert!(private.iter().any(|t| t == "0 h of 72 h"), "{private:?}");
    // A private torrent whose own limits have no ratio says only its
    // ratio: the private default did not take one away.
    let mut own = s.item(st.seeding);
    let live = own.live.as_mut().expect("seeding live");
    live.private = true;
    live.seed_limits.ratio = None;
    let own = s.cx.update(|_, cx| {
        numbers(&own, cx)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    });
    assert!(own.iter().any(|t| t == "Ratio 0.00"), "{own:?}");
    // A public torrent with no ratio limit says only its ratio.
    let mut public = s.item(st.seeding);
    let live = public.live.as_mut().expect("seeding live");
    live.seed_limits.ratio = None;
    let public = s.cx.update(|_, cx| {
        numbers(&public, cx)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    });
    assert!(public.iter().any(|t| t == "Ratio 0.00"), "{public:?}");
    let failed = s.item(st.failed);
    let words = s.cx.update(|_, cx| match failed.note {
        Some(Note::Failed(r)) => r.message(cx.global::<I18n>()),
        _ => String::new(),
    });
    assert!(words.starts_with("Its folder was deleted"), "{words}");
}

#[gpui::test]
fn each_button_calls_the_service_once(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    // A second press before the first is answered does nothing.
    let view = s.view.clone();
    let id = st.downloading;
    s.cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.act(id, Act::Pause, window, cx);
            v.act(id, Act::Pause, window, cx);
        });
    });
    s.cx.run_until_parked();
    assert_eq!(s.calls(), [format!("pause {}", st.downloading)]);
    s.click(sel("resume", st.downloading));
    assert_eq!(s.calls().len(), 2, "the button pressed once");
    assert_eq!(s.item(st.downloading).state, DownloadState::Downloading);
    s.click(sel("pause", st.downloading));
    assert_eq!(s.item(st.downloading).state, DownloadState::Paused);
    s.click(sel("resume", st.paused));
    s.click(sel("retry", st.held));
    s.click(sel("stop-seeding", st.seeding));
    assert_eq!(
        s.calls()[3..],
        [
            format!("resume {}", st.paused),
            format!("retry {}", st.held),
            format!("stop seeding {}", st.seeding),
        ]
    );
    assert_eq!(s.item(st.seeding).state, DownloadState::Done);
    assert!(s.view.read_with(s.cx, |v, _| v.error().is_none()));
}

#[gpui::test]
fn a_refused_action_is_said_above_the_list(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    // Paused behind the screen's back: the button it shows is stale.
    st.fx.service.pause(st.downloading).unwrap();
    s.click(sel("pause", st.downloading));
    let error = s.view.read_with(s.cx, |v, _| v.error().cloned());
    assert_eq!(
        error.as_deref(),
        Some("That cannot be done with the download as it is now.")
    );
    assert!(s.drawn("downloads-error").is_some());
    assert!(
        s.drawn(sel("resume", st.downloading)).is_some(),
        "read again"
    );
}

#[gpui::test]
fn remove_asks_first_and_keeps_the_library_copy_unless_ticked(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    s.click(sel("remove", st.downloading));
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert!(
        !dialog.read_with(s.cx, |d, _| d.asks_library_copy()),
        "nothing in the library yet"
    );
    assert!(s.drawn("downloads-remove-library").is_none());
    s.click("downloads-remove-cancel");
    assert!(s.view.read_with(s.cx, |v, _| v.dialog().is_none()));
    assert!(s.calls().is_empty(), "cancel removes nothing");

    s.click(sel("remove", st.seeding));
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert!(dialog.read_with(s.cx, |d, _| d.asks_library_copy()));
    assert_eq!(
        dialog.read_with(s.cx, |d, _| d.facts()),
        "downloads-remove-facts-keep",
        "the engine's copy goes, the library's stays"
    );
    assert!(
        !dialog.read_with(s.cx, |d, _| d.deletes_library_copy()),
        "off by default"
    );
    s.click("downloads-remove-confirm");
    assert_eq!(s.calls(), [format!("remove {} false", st.seeding)]);
    assert!(
        s.view
            .read_with(s.cx, |v, _| v.items().iter().all(|i| i.id != st.seeding)),
        "its row is gone"
    );

    s.click(sel("remove", st.done));
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert_eq!(
        dialog.read_with(s.cx, |d, _| d.facts()),
        "downloads-remove-facts-done-keep",
        "a done download has no engine copy left to delete"
    );
    s.click("downloads-remove-library");
    assert!(dialog.read_with(s.cx, |d, _| d.deletes_library_copy()));
    assert_eq!(
        dialog.read_with(s.cx, |d, _| d.facts()),
        "downloads-remove-facts-done-delete"
    );
    s.click("downloads-remove-confirm");
    assert_eq!(s.calls()[1], format!("remove {} true", st.done));
}

/// Whether there is a library copy to ask about is the download's
/// record, not its state: a failed one may have placed files, and one
/// waiting on its folder has none yet.
#[gpui::test]
fn the_library_copy_is_asked_about_when_files_went_there(cx: &mut TestAppContext) {
    let mut lost = placed(1, DownloadState::Failed);
    lost.download.error = Some("lost".into());
    let waiting = row(2, DownloadState::Placing);
    let rows = vec![lost, waiting];
    let mut s = open(Counting::of_rows(rows, None), 1280.0, cx);
    s.click(sel("remove", DownloadId::from_raw(1)));
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert!(dialog.read_with(s.cx, |d, _| d.asks_library_copy()));
    s.press("escape");
    s.click(sel("remove", DownloadId::from_raw(2)));
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert!(
        !dialog.read_with(s.cx, |d, _| d.asks_library_copy()),
        "nothing placed yet"
    );
    assert_eq!(
        dialog.read_with(s.cx, |d, _| d.facts()),
        "downloads-remove-facts"
    );
}

#[gpui::test]
fn a_link_conflict_offers_the_work_and_keeping_the_link(cx: &mut TestAppContext) {
    let st = states();
    st.fx.service.note_conflict(st.done);
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let item = s.item(st.done);
    assert!(item.note.as_ref().is_some_and(Note::is_conflict));
    assert_eq!(item.group, Group::Attention);
    assert_eq!(
        item.acts(),
        [
            Act::OpenWork,
            Act::KeepLink,
            Act::LinkPicked,
            Act::Unlink,
            Act::Remove
        ]
    );
    let route = item.work.expect("the tracker entry it was picked for");
    s.click(sel("open-work", st.done));
    assert_eq!(*s.went.borrow(), [route]);
    assert!(
        s.calls().is_empty(),
        "opening a page asks the service nothing"
    );
    s.click(sel("keep-link", st.done));
    assert_eq!(s.calls(), [format!("keep link {}", st.done)]);
    assert_eq!(s.item(st.done).note, None);
    assert_eq!(s.item(st.done).group, Group::Done);
}

/// The line names both entries when their titles are known, and says
/// it plainly otherwise; the other two answers call the service.
#[gpui::test]
fn a_link_conflict_names_both_entries_and_can_relink_or_unlink(cx: &mut TestAppContext) {
    let st = states();
    st.fx.service.note_conflict(st.done);
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let line = |current: Option<&str>, picked: Option<&str>, s: &mut Screen<'_>| {
        let (current, picked) = (
            current.map(SharedString::from),
            picked.map(SharedString::from),
        );
        s.cx.update(|_, cx| conflict_text(current.as_ref(), picked.as_ref(), cx).to_string())
    };
    assert_eq!(
        line(Some("Lantern Atlas"), Some("Salt Road"), &mut s),
        "Its work is linked to Lantern Atlas on the tracker, not to Salt Road."
    );
    assert_eq!(
        line(None, Some("Salt Road"), &mut s),
        "Its work is linked to another tracker entry, and the link was left as it is."
    );
    let labels =
        s.cx.update(|_, cx| [Act::LinkPicked, Act::Unlink].map(|a| cx.t(a.label()).to_string()));
    assert_eq!(labels, ["Link to this download's entry", "Unlink"]);
    let Some(Note::Conflict { picked, .. }) = s.item(st.done).note else {
        panic!("a conflict");
    };
    assert!(picked.is_some(), "the title it was picked under");
    s.click(sel("link-picked", st.done));
    assert_eq!(
        s.calls(),
        [format!("settle link {} Picked", st.done)],
        "the service settles it"
    );
}

/// The entry the work is linked to is the one its own local work's link
/// names, not another work's; the picked one is the download's target.
#[gpui::test]
fn a_link_conflict_names_the_entry_its_work_is_linked_to(cx: &mut TestAppContext) {
    use crate::services::{
        convert,
        library::tests::work,
        model::{LocalSnapshot, RemoteSnapshot},
        worker::Event,
    };
    use tracker::{ListStatus, MediaKind as RKind, RemoteId, fake};
    globals(cx);
    let st = states();
    let services = cx.new(|_| Services::detached());
    let remote = RemoteSnapshot {
        entries: vec![
            fake::entry(RKind::Manga, 4, "Lantern Atlas", ListStatus::Current, 0),
            fake::entry(RKind::Manga, 6, "Salt Road", ListStatus::Planning, 0),
        ],
        ..RemoteSnapshot::default()
    };
    // Another work, linked to the picked entry, comes first.
    let local = LocalSnapshot {
        works: vec![
            work(8, "Salt Road", 1, 0, Some(6)),
            work(7, "Example Manga", 1, 0, Some(4)),
        ],
    };
    services.update(cx, |s, cx| {
        s.apply(Event::Remote(Arc::new(remote)), cx);
        s.apply(Event::Local(Arc::new(local)), cx);
    });
    let mut d = st.fx.stored(st.done);
    d.work = Some(domain::ids::WorkId::from_raw(7));
    d.target = Some(domain::download::DownloadTarget {
        tracker: domain::tracker::TrackerKey::new("example-tracker").unwrap(),
        remote_id: convert::to_domain_remote(RemoteId(6)),
    });
    let note = services.read_with(cx, |s, _| conflict_note(&d, s));
    assert_eq!(
        note,
        Note::Conflict {
            current: Some("Lantern Atlas".into()),
            picked: Some("Salt Road".into()),
        }
    );
}

#[gpui::test]
fn unlinking_a_conflict_asks_the_service(cx: &mut TestAppContext) {
    let st = states();
    st.fx.service.note_conflict(st.done);
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    s.click(sel("unlink", st.done));
    assert_eq!(s.calls(), [format!("settle link {} Unlink", st.done)]);
}

#[gpui::test]
fn the_title_opens_the_work_page(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let route = s.item(st.downloading).work.unwrap();
    s.click(sel("title", st.downloading));
    assert_eq!(*s.went.borrow(), [route]);
}

#[gpui::test]
fn idle_frames_draw_nothing_and_new_numbers_draw_once(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let before = s.frames();
    s.cx.executor().advance_clock(Duration::from_secs(10));
    s.cx.run_until_parked();
    s.changed();
    s.changed();
    assert_eq!(s.frames(), before, "the same rows draw nothing");
    let engine = st.fx.launcher.engine();
    engine
        .set_rates(st.fx.hash(st.downloading), 3_000_000, 50_000)
        .unwrap();
    st.fx.service.pump_now();
    s.changed();
    assert_eq!(s.frames(), before + 1, "new numbers, one frame");
    // Hidden, it reads nothing.
    s.view.update(s.cx, |v, cx| v.set_visible(false, cx));
    engine
        .set_rates(st.fx.hash(st.downloading), 4_000_000, 50_000)
        .unwrap();
    st.fx.service.pump_now();
    s.changed();
    assert_eq!(s.frames(), before + 1);
}

/// A download in `state`, made here.
fn row(raw: i64, state: DownloadState) -> DownloadRow {
    let byte = u8::try_from(raw % 251).unwrap();
    let mut hash = [byte; 20];
    hash[..8].copy_from_slice(&raw.to_be_bytes());
    DownloadRow {
        download: Download {
            id: DownloadId::from_raw(raw),
            info_hash: InfoHash::V1(hash),
            kind: MediaKind::Manga,
            name: format!("Example Manga {raw}"),
            magnet: None,
            has_torrent: true,
            feed: None,
            release_title: format!("Example Manga v{raw:02}\u{202e}\n(Group A)"),
            target: None,
            work: None,
            work_title: Some("Example Manga".into()),
            library_root: None,
            state,
            error: None,
            selected_bytes: 300 << 20,
            downloaded: 100 << 20,
            uploaded: 0,
            added_at: Timestamp::from_millis(raw),
            completed_at: None,
            seed_until: None,
            delete_library_copy: false,
            link_conflict: false,
            purpose: domain::download::DownloadPurpose::Download,
        },
        live: None,
        held: None,
        moving: false,
    }
}

/// A download in `state` whose placement started.
fn placed(raw: i64, state: DownloadState) -> DownloadRow {
    let mut r = row(raw, state);
    r.download.library_root = Some(PathBuf::from("/srv/example/Manga"));
    r
}

fn many(n: i64) -> Vec<DownloadRow> {
    (1..=n).map(|i| row(i, DownloadState::Paused)).collect()
}

#[gpui::test]
fn a_release_title_is_shown_on_one_clean_line(cx: &mut TestAppContext) {
    let mut s = open(Counting::of_rows(many(1), None), 1280.0, cx);
    let item = s.item(DownloadId::from_raw(1));
    assert_eq!(item.release.as_ref(), "Example Manga v01 (Group A)");
}

#[gpui::test]
fn a_thousand_downloads_draw_only_the_rows_in_view(cx: &mut TestAppContext) {
    let mut s = open(Counting::of_rows(many(1000), None), 1280.0, cx);
    assert_eq!(s.view.read_with(s.cx, |v, _| v.shown().len()), 1000);
    assert!(s.drawn(sel("row", DownloadId::from_raw(1))).is_some());
    assert!(s.drawn(sel("row", DownloadId::from_raw(40))).is_none());
    assert!(s.drawn(sel("row", DownloadId::from_raw(1000))).is_none());
    let list = s.bounds("downloads-list");
    let window = s.cx.update(|window, _| window.viewport_size());
    assert!(list.bottom() <= window.height, "the list scrolls inside");
}

#[gpui::test]
fn the_filters_show_their_rows_with_counts(cx: &mut TestAppContext) {
    let mut rows = many(3);
    rows.push(row(4, DownloadState::Seeding));
    rows.push(row(5, DownloadState::Done));
    let mut s = open(Counting::of_rows(rows, None), 1280.0, cx);
    assert!(
        s.drawn("downloads-filter-attention").is_none(),
        "no tab with nothing in it"
    );
    s.click("downloads-filter-seeding");
    let shown: Vec<i64> = s
        .view
        .read_with(s.cx, |v, _| v.shown().iter().map(|i| i.id.raw()).collect());
    assert_eq!(shown, [4]);
    s.click("downloads-filter-active");
    assert_eq!(s.view.read_with(s.cx, |v, _| v.shown().len()), 3);
}

#[gpui::test]
fn open_folder_opens_the_works_library_folder(cx: &mut TestAppContext) {
    let folder = PathBuf::from("/srv/example/Manga/Example Manga");
    let rows = vec![row(1, DownloadState::Done)];
    let mut s = open(Counting::of_rows(rows, Some(folder.clone())), 1280.0, cx);
    s.click(sel("open-folder", DownloadId::from_raw(1)));
    assert_eq!(s.calls(), [format!("folder {}", DownloadId::from_raw(1))]);
    assert_eq!(s.cx.opened_path(), Some(folder));
}

#[gpui::test]
fn torrents_no_download_names_are_said_kept(cx: &mut TestAppContext) {
    let control = Counting::of_rows(vec![row(1, DownloadState::Downloading)], None);
    control.strays.store(2, std::sync::atomic::Ordering::SeqCst);
    let mut s = open(control, 1280.0, cx);
    assert!(s.drawn("downloads-strays").is_some());
    s.control
        .strays
        .store(0, std::sync::atomic::Ordering::SeqCst);
    s.changed();
    assert!(
        s.drawn("downloads-strays").is_none(),
        "gone once read again"
    );
}

#[gpui::test]
fn with_no_download_it_says_so(cx: &mut TestAppContext) {
    let mut s = open(Counting::of_rows(Vec::new(), None), 1280.0, cx);
    assert!(s.drawn("downloads-empty").is_some());
    assert!(s.drawn("downloads-filter-all").is_none());
}

#[gpui::test]
fn at_2560_px_the_list_keeps_its_width_in_the_middle(cx: &mut TestAppContext) {
    let mut s = open(Counting::of_rows(many(5), None), 2560.0, cx);
    let list = s.bounds("downloads-list");
    assert_eq!(list.size.width, LIST_MAX);
    let left = list.left();
    let right = px(2560.0) - list.right();
    assert!((left - right).abs() < px(1.0), "{left:?} {right:?}");
    let id = DownloadId::from_raw(1);
    let text = s.bounds(sel("release", id));
    let actions = s.bounds(sel("actions", id));
    assert!(actions.left() >= text.right(), "buttons beside the text");
}

#[gpui::test]
fn at_360_px_the_buttons_go_under_the_text(cx: &mut TestAppContext) {
    let mut rows = many(2);
    rows.push(row(3, DownloadState::Seeding));
    let mut s = open(Counting::of_rows(rows, None), 360.0, cx);
    let list = s.bounds("downloads-list");
    assert!(list.right() <= px(360.0));
    for raw in [1, 3] {
        let id = DownloadId::from_raw(raw);
        let row = s.bounds(sel("row", id));
        let info = s.bounds(sel("info", id));
        let actions = s.bounds(sel("actions", id));
        assert!(actions.top() >= info.bottom(), "under the text");
        assert!(actions.bottom() <= row.bottom(), "inside its row");
        assert!(row.right() <= list.right() + px(1.0));
        let remove = s.bounds(sel("remove", id));
        assert!(remove.right() <= list.right(), "no button past the edge");
    }
}

#[gpui::test]
fn tab_walks_past_the_rows_in_view_and_enter_presses(cx: &mut TestAppContext) {
    let mut s = open(Counting::of_rows(many(200), None), 1280.0, cx);
    s.click_now(sel("resume", DownloadId::from_raw(1)));
    s.cx.run_until_parked();
    // Two stops a row: resume, then remove.
    for _ in 0..(2 * 59) {
        s.cx.simulate_keystrokes("tab");
    }
    s.cx.run_until_parked();
    let far = DownloadId::from_raw(60);
    assert!(s.drawn(sel("row", far)).is_some(), "scrolled into view");
    assert!(s.on_row(Control::Button(far, Act::Resume)));
    s.press("enter");
    assert_eq!(s.calls().last(), Some(&format!("resume {far}")));
}

#[gpui::test]
fn the_dialog_holds_tab_closes_on_escape_and_gives_focus_back(cx: &mut TestAppContext) {
    let rows = vec![
        placed(1, DownloadState::Done),
        placed(2, DownloadState::Done),
    ];
    let mut s = open(Counting::of_rows(rows, None), 1280.0, cx);
    let id = DownloadId::from_raw(1);
    s.click_now(sel("open-folder", id));
    s.cx.simulate_keystrokes("tab");
    assert!(s.on_row(Control::Button(id, Act::Remove)));
    s.press("enter");
    assert!(s.drawn("downloads-remove-dialog").is_some());
    assert_eq!(s.in_dialog(), Some("cancel"), "Cancel first");
    // Tab stays in the dialog: the box, Cancel, Remove, round again.
    let mut seen = Vec::new();
    for _ in 0..6 {
        s.cx.simulate_keystrokes("tab");
        seen.push(s.in_dialog().expect("focus stays in the dialog"));
    }
    assert_eq!(
        seen,
        ["confirm", "check", "cancel", "confirm", "check", "cancel"]
    );
    s.press("escape");
    assert!(s.drawn("downloads-remove-dialog").is_none());
    assert!(s.calls().iter().all(|c| !c.starts_with("remove")));
    assert!(
        s.on_row(Control::Button(id, Act::Remove)),
        "back on its button"
    );
    // Enter on the box ticks it; Enter on Remove removes with it.
    s.press("enter");
    s.cx.simulate_keystrokes("shift-tab");
    assert_eq!(s.in_dialog(), Some("check"));
    s.press("enter");
    let dialog = s.view.read_with(s.cx, |v, _| v.dialog().cloned()).unwrap();
    assert!(dialog.read_with(s.cx, |d, _| d.deletes_library_copy()));
    s.cx.simulate_keystrokes("tab tab");
    assert_eq!(s.in_dialog(), Some("confirm"));
    s.press("enter");
    assert_eq!(s.calls().last(), Some(&format!("remove {id} true")));
    assert!(s.drawn("downloads-remove-dialog").is_none());
}

/// Cancel gives focus back to the Remove button of the same download,
/// wherever its row went meanwhile; if its row went away, to the list.
#[gpui::test]
fn cancel_gives_focus_back_to_the_same_row_after_a_reorder(cx: &mut TestAppContext) {
    let rows = vec![
        placed(1, DownloadState::Done),
        placed(2, DownloadState::Done),
    ];
    let mut s = open(Counting::of_rows(rows, None), 1280.0, cx);
    let id = DownloadId::from_raw(2);
    s.click(sel("remove", id));
    // Download 1 fails meanwhile: it moves to the top, 2 stays second,
    // and a new one comes first in the list.
    {
        let mut rows = s.control.rows.lock().unwrap();
        rows[0].download.state = DownloadState::Failed;
        rows[0].download.error = Some("lost".into());
        rows.insert(0, placed(3, DownloadState::Failed));
        rows[0].download.error = Some("lost".into());
    }
    s.changed();
    let order: Vec<i64> = s
        .view
        .read_with(s.cx, |v, _| v.shown().iter().map(|i| i.id.raw()).collect());
    assert_eq!(order, [3, 1, 2]);
    s.press("escape");
    assert!(s.on_row(Control::Button(id, Act::Remove)), "same row");

    // Its row goes while the dialog is open.
    s.press("enter");
    assert!(s.view.read_with(s.cx, |v, _| v.dialog().is_some()));
    s.control
        .rows
        .lock()
        .unwrap()
        .retain(|r| r.download.id != id);
    s.changed();
    s.press("escape");
    let view = s.view.clone();
    assert!(
        s.cx.update(|window, cx| view.read(cx).focus.is_focused(window)),
        "on the list, not on a button no longer drawn"
    );
}

/// A second press that comes after the first is answered but before the
/// rows are read again acts on a button that is no longer right: it is
/// held until the fresh rows are in.
#[gpui::test]
fn a_press_on_a_row_not_yet_read_again_does_nothing(cx: &mut TestAppContext) {
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    let view = s.view.clone();
    let id = st.downloading;
    s.cx.update(|window, cx| view.update(cx, |v, cx| v.act(id, Act::Pause, window, cx)));
    // Run until the action is answered, and not further.
    while s.view.read_with(s.cx, |v, _| v.running.contains_key(&id)) {
        assert!(s.cx.executor().tick(), "the action runs");
    }
    assert_eq!(
        s.item(id).state,
        DownloadState::Downloading,
        "not read again yet"
    );
    s.cx.update(|window, cx| view.update(cx, |v, cx| v.act(id, Act::Pause, window, cx)));
    s.cx.run_until_parked();
    assert_eq!(s.calls(), [format!("pause {id}")], "one pause");
    assert!(
        s.view.read_with(s.cx, |v, _| v.error().is_none()),
        "no refusal to show"
    );
    assert_eq!(s.item(id).state, DownloadState::Paused);
    // Once read again, the row's button works.
    s.click(sel("resume", id));
    assert_eq!(s.calls().len(), 2);
}

/// Two changes while a read runs give one more read, of the latest rows.
#[gpui::test]
fn changes_during_a_read_are_read_once_more(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::SeqCst;
    let mut s = open(Counting::of_rows(many(1), None), 1280.0, cx);
    let id = DownloadId::from_raw(1);
    let reads = s.control.reads.load(SeqCst);
    s.services.update(s.cx, |_, cx| cx.emit(Changed::Status));
    // Run until that read took its rows, and not further.
    while s.control.reads.load(SeqCst) == reads {
        assert!(s.cx.executor().tick(), "the read runs");
    }
    for state in [DownloadState::Downloading, DownloadState::Seeding] {
        s.control.rows.lock().unwrap()[0].download.state = state;
        s.services.update(s.cx, |_, cx| cx.emit(Changed::Status));
    }
    s.cx.run_until_parked();
    assert_eq!(s.item(id).state, DownloadState::Seeding, "the latest");
    assert_eq!(s.control.reads.load(SeqCst), reads + 2, "one read more");
}

/// Where the player is in an episode, reported four times a second,
/// changes nothing the screen shows: those reports read nothing. Another
/// episode, or the downloads' numbers, read again.
#[gpui::test]
fn reports_of_where_the_player_is_read_nothing(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::SeqCst;
    let mut s = open(Counting::of_rows(many(1), None), 1280.0, cx);
    let report = |s: &mut Screen<'_>, chapter: i64, at: f64| {
        let mut snapshot = player::Snapshot::default();
        snapshot.position = player::ipc::MediaTime::from_secs(at);
        snapshot.duration = player::ipc::MediaTime::from_secs(1440.0);
        let now = crate::services::playback::NowPlaying {
            episode: Some(Episode::Chapter(ChapterId::from_raw(chapter))),
            snapshot,
            ..crate::services::playback::NowPlaying::default()
        };
        s.services.update(s.cx, |services, cx| {
            services.apply(
                crate::services::worker::Event::NowPlaying(Arc::new(now)),
                cx,
            );
        });
        s.cx.run_until_parked();
    };
    let reads = s.control.reads.load(SeqCst);
    report(&mut s, 1, 0.0);
    assert_eq!(s.control.reads.load(SeqCst), reads + 1, "an episode starts");
    for tick in 1..=8 {
        report(&mut s, 1, f64::from(tick) / 4.0);
    }
    assert_eq!(s.control.reads.load(SeqCst), reads + 1, "only further on");
    report(&mut s, 2, 0.0);
    assert_eq!(s.control.reads.load(SeqCst), reads + 2, "another episode");
    s.changed();
    assert_eq!(s.control.reads.load(SeqCst), reads + 3, "the downloads");
}

/// A screen opened after the player reported a while reads on the next
/// change of the downloads: the reports came before it.
#[gpui::test]
fn a_screen_opened_while_an_episode_plays_reads_the_next_change(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::SeqCst;
    let s = open(Counting::of_rows(many(1), None), 1280.0, cx);
    for tick in 0..3 {
        let mut snapshot = player::Snapshot::default();
        snapshot.position = player::ipc::MediaTime::from_secs(f64::from(tick));
        let now = crate::services::playback::NowPlaying {
            episode: Some(Episode::Chapter(ChapterId::from_raw(1))),
            snapshot,
            ..crate::services::playback::NowPlaying::default()
        };
        s.services.update(s.cx, |services, cx| {
            services.apply(
                crate::services::worker::Event::NowPlaying(Arc::new(now)),
                cx,
            );
        });
    }
    let control = Counting::of_rows(many(1), None);
    let given = Arc::clone(&control) as Arc<dyn DownloadControl>;
    let services = s.services.clone();
    let late =
        s.cx.new(|cx| DownloadsView::with_control(services, given, cx));
    late.update(s.cx, |v, cx| v.set_visible(true, cx));
    s.cx.run_until_parked();
    let reads = control.reads.load(SeqCst);
    s.services.update(s.cx, |_, cx| cx.emit(Changed::Status));
    s.cx.run_until_parked();
    assert_eq!(control.reads.load(SeqCst), reads + 1);
}

/// A report after the player saved where it is reads again: the row
/// shows where the episode was left ("Watching · 08:15") and whether it
/// was watched, from what was saved.
#[gpui::test]
fn a_report_after_a_saved_position_reads_again(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::SeqCst;
    let mut s = open(Counting::of_rows(many(1), None), 1280.0, cx);
    let report = |s: &mut Screen<'_>, at: f64| {
        let mut snapshot = player::Snapshot::default();
        snapshot.position = player::ipc::MediaTime::from_secs(at);
        let now = crate::services::playback::NowPlaying {
            episode: Some(Episode::Chapter(ChapterId::from_raw(1))),
            snapshot,
            ..crate::services::playback::NowPlaying::default()
        };
        s.services.update(s.cx, |services, cx| {
            services.apply(
                crate::services::worker::Event::NowPlaying(Arc::new(now)),
                cx,
            );
        });
        s.cx.run_until_parked();
    };
    report(&mut s, 0.0);
    report(&mut s, 0.25);
    let reads = s.control.reads.load(SeqCst);
    s.services
        .read_with(s.cx, |services, _| services.count_progress_save());
    report(&mut s, 10.0);
    assert_eq!(s.control.reads.load(SeqCst), reads + 1, "saved");
    report(&mut s, 10.25);
    assert_eq!(
        s.control.reads.load(SeqCst),
        reads + 1,
        "nothing saved since"
    );
}

/// The role, label and toggled state of the node of the last
/// accessibility tree whose element is `id`.
fn a11y_toggle(s: &mut Screen<'_>, id: &str) -> Vec<(String, Option<String>, Option<String>)> {
    s.cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let json =
        s.cx.update(|window, _| window.debug_a11y_tree_json())
            .expect("a tree was built");
    let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
    let element = format!("Name({id:?})");
    tree["nodes"]
        .as_object()
        .unwrap()
        .values()
        .filter(|n| n["element_id"].as_str() == Some(element.as_str()))
        .map(|n| {
            (
                n["aria"]["role"].as_str().unwrap_or_default().to_owned(),
                n["aria"]["label"].as_str().map(str::to_owned),
                n["aria"]["toggled"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[gpui::test]
fn the_library_copy_box_is_a_checkbox_for_a_screen_reader(cx: &mut TestAppContext) {
    use crate::i18n::Translate as _;
    let st = states();
    let mut s = open(Counting::over(&st.fx.service), 1280.0, cx);
    s.cx.simulate_accessibility_activation();
    s.click(sel("remove", st.done));
    let label =
        s.cx.update(|_, cx| cx.t("downloads-remove-library").to_string());
    assert_eq!(
        a11y_toggle(&mut s, "downloads-remove-library"),
        [(
            "CheckBox".to_owned(),
            Some(label.clone()),
            Some("False".to_owned())
        )]
    );
    s.click("downloads-remove-library");
    assert_eq!(
        a11y_toggle(&mut s, "downloads-remove-library"),
        [("CheckBox".to_owned(), Some(label), Some("True".to_owned()))],
        "ticked"
    );
}

mod anime;
