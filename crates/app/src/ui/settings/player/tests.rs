// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings → Player on a test window: choices go to `settings.toml`. No
//! program is started: the mpv check is a fake, or not there at all.

use std::sync::{Arc, Mutex};

use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use player::process::{MIN_VERSION, Version};

use super::*;
use crate::{
    account::Account,
    feeds::FeedsService,
    links::LinkInbox,
    settings::{Settings, SettingsStore},
    ui::{
        feeds::FeedsView,
        folders::FoldersView,
        login::LoginView,
        settings::{Section, SettingsView},
    },
};

const EN: Lang = Lang::plain(Language::English);
const JA: Lang = Lang::plain(Language::Japanese);

struct Screen<'a> {
    player: Entity<PlayerView>,
    settings: Entity<SettingsView>,
    dir: tempfile::TempDir,
    cx: &'a mut VisualTestContext,
}

fn open(cx: &mut TestAppContext, width: f32) -> Screen<'_> {
    let services = cx.new(|_| Services::detached());
    open_on(services, cx, width)
}

/// The page on `services`.
fn open_on(services: Entity<Services>, cx: &mut TestAppContext, width: f32) -> Screen<'_> {
    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::load(dir.path().join("settings.toml"));
    cx.update(|cx| {
        cx.set_global(Prefs::new(store));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
    let (settings, cx) = cx.add_window_view(move |_, cx| {
        let inbox = cx.new(|_| LinkInbox::default());
        let account = cx.new(|cx| Account::new(services.clone(), &inbox, cx));
        let login = cx.new(|cx| LoginView::new(account, services.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(services.clone(), cx));
        let feeds = cx.new(|cx| FeedsView::new(FeedsService::detached(), cx));
        SettingsView::new(services, login, folders, feeds, cx)
    });
    cx.simulate_resize(size(px(width), px(1400.0)));
    settings.update(cx, |s, cx| s.show(Section::Player, cx));
    let player = settings.read_with(cx, |s, _| s.player().clone());
    player.update(cx, |p, _| p.set_volatile(Volatile::none()));
    cx.run_until_parked();
    Screen {
        player,
        settings,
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

    fn saved(&self) -> Settings {
        SettingsStore::load(self.dir.path().join("settings.toml"))
            .get()
            .clone()
    }

    fn type_in(&mut self, which: PlayerNumber, text: &str) {
        let field = self
            .player
            .read_with(self.cx, |p, _| p.field(which).clone());
        field.update(self.cx, TextField::clear);
        field.update(self.cx, |f, cx| f.insert(text, cx));
        self.cx.run_until_parked();
    }

    fn set_probe(&mut self, answer: MpvState) -> Arc<Mutex<Vec<Option<PathBuf>>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        self.cx.update(|_, cx| {
            cx.set_global(MpvProbe(Arc::new(move |p: Option<&Path>| {
                log.lock().unwrap().push(p.map(Path::to_path_buf));
                answer.clone()
            })));
        });
        asked
    }
}

#[test]
fn typed_numbers_are_checked() {
    assert_eq!(parse_seeders("5"), Ok(5));
    assert_eq!(parse_seeders(" 0 "), Ok(0));
    assert_eq!(parse_seeders("9999"), Ok(9999));
    for bad in ["10000", "-1", "", "five", "2.5"] {
        assert_eq!(parse_seeders(bad), Err("player-error-seeders"), "{bad}");
    }
    assert_eq!(parse_watched("85").map(WatchedThreshold::permille), Ok(850));
    assert_eq!(parse_watched("50").map(WatchedThreshold::permille), Ok(500));
    assert_eq!(
        parse_watched("100").map(WatchedThreshold::permille),
        Ok(1000)
    );
    for bad in ["49", "101", "", "eighty", "85.5", "65535", "6554"] {
        assert_eq!(parse_watched(bad), Err("player-error-watched"), "{bad}");
    }
    assert_eq!(watched_text(WatchedThreshold::DEFAULT), "85");
    assert_eq!(
        watched_text(WatchedThreshold::from_permille(851).unwrap()),
        "86"
    );
    assert_eq!(watched_text(WatchedThreshold::MAX), "100");
}

#[test]
fn hand_edited_qualities_show_on_the_nearest_segment() {
    assert_eq!(nearest(Resolution::P1440), 1);
    assert_eq!(nearest(Resolution::P480), 2);
    assert_eq!(nearest(Resolution::Other(4000)), 0);
    assert_eq!(nearest(Resolution::P2160), 0);
    assert_eq!(nearest(Resolution::P720), 2);
}

#[test]
fn every_language_has_a_label_and_each_refusal_a_message() {
    let labels: std::collections::BTreeSet<_> = crate::settings::player::LANGUAGES
        .into_iter()
        .map(lang_label)
        .collect();
    assert_eq!(
        labels.len(),
        crate::settings::player::LANGUAGES.len(),
        "all apart"
    );
    assert_eq!(lang_label(Lang::plain(Language::Raw)), "player-lang-raw");
    let at = Some(PathBuf::from("/opt/mpv"));
    let refused = |problem| MpvState::Refused {
        path: at.clone(),
        problem,
    };
    for (state, id) in [
        (MpvState::Missing, "player-mpv-error-not-found"),
        (
            MpvState::TooOld {
                path: None,
                version: Version::new(0, 1, 0),
            },
            "player-mpv-error-too-old",
        ),
        (refused(FindError::NotFound), "player-mpv-error-not-found"),
        (
            refused(FindError::NotAbsolute),
            "folders-error-not-absolute",
        ),
        (
            refused(FindError::NotAFile),
            "player-mpv-error-not-a-program",
        ),
        (
            refused(FindError::NotExecutable),
            "player-mpv-error-not-a-program",
        ),
        (
            refused(FindError::Writable(player::process::Checked::Folder)),
            "player-mpv-error-others-can-change",
        ),
        (
            refused(FindError::Owner(player::process::Checked::Binary)),
            "player-mpv-error-others-can-change",
        ),
        (refused(FindError::SetId), "player-mpv-error-set-id"),
        (refused(FindError::NoVersion), "player-mpv-error-no-version"),
        (
            MpvState::NoSandbox { path: None },
            "player-mpv-error-no-sandbox",
        ),
    ] {
        assert_eq!(mpv_problem(&state), Some(id), "{state:?}");
    }
    for state in [
        MpvState::Unchecked,
        MpvState::Checking,
        MpvState::Failed { path: None },
        MpvState::Ready {
            path: PathBuf::from("/usr/bin/mpv"),
            version: MIN_VERSION,
        },
    ] {
        assert_eq!(mpv_problem(&state), None);
    }
}

#[gpui::test]
fn switches_segments_and_the_menu_save_at_once(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    for id in [
        "player-hwdec:true",
        "player-own-config:false",
        "player-always-choose:false",
        "player-show-subtitles:true",
        "player-auto-next:true",
    ] {
        s.click(id);
    }
    s.click("player-quality-2160");
    let keeps = s.player.read_with(s.cx, |p, _| p.keeps.clone());
    keeps.update(s.cx, |k, cx| k.pick(2, cx));
    s.cx.run_until_parked();
    let saved = s.saved();
    let p = &saved.player;
    assert!(!p.hwdec && p.own_config && p.always_choose && !p.subtitles && !p.auto_next);
    assert_eq!(p.quality, Resolution::P2160);
    assert_eq!(saved.stream_cache.play, PlayKeeps::Ask);
    // Flipped back from the page as it is drawn now.
    s.click("player-hwdec:false");
    assert!(s.saved().player.hwdec);
}

#[test]
fn video_shows_in_the_window_unless_it_is_not_available() {
    use VideoPlace::{InWindow, Separate};
    assert_eq!(video_shown(None, true), InWindow);
    assert_eq!(video_shown(Some(InWindow), true), InWindow);
    assert_eq!(video_shown(Some(Separate), true), Separate);
    for saved in [None, Some(InWindow), Some(Separate)] {
        assert_eq!(video_shown(saved, false), Separate, "{saved:?}");
    }
}

#[gpui::test]
fn where_video_plays_saves_on_the_click(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    assert!(s.player.read_with(s.cx, |p, _| p.in_window_available()));
    assert_eq!(s.saved().player.video, None, "not chosen until clicked");
    s.click("player-video-separate");
    assert_eq!(s.saved().player.video, Some(VideoPlace::Separate));
    s.click("player-video-in-window");
    assert_eq!(s.saved().player.video, Some(VideoPlace::InWindow));
}

#[gpui::test]
fn without_the_in_window_player_only_the_separate_window_is_picked(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    s.player
        .update(s.cx, |p, cx| p.set_in_window_available(false, cx));
    assert!(!s.player.read_with(s.cx, |p, _| p.in_window_available()));
    s.click("player-video-in-window");
    assert_eq!(
        s.saved().player.video,
        None,
        "in the window cannot be picked"
    );
    s.click("player-video-separate");
    assert_eq!(s.saved().player.video, Some(VideoPlace::Separate));
    s.click("player-video-in-window");
    assert_eq!(s.saved().player.video, Some(VideoPlace::Separate));
    // Available again: it can be picked.
    s.player
        .update(s.cx, |p, cx| p.set_in_window_available(true, cx));
    s.click("player-video-in-window");
    assert_eq!(s.saved().player.video, Some(VideoPlace::InWindow));
}

#[gpui::test]
fn numbers_save_when_valid_and_say_why_when_not(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    let text = |s: &mut Screen<'_>, which| {
        let field = s.player.read_with(s.cx, |p, _| p.field(which).clone());
        field.read_with(s.cx, |f, _| f.text().to_owned())
    };
    assert_eq!(text(&mut s, PlayerNumber::Seeders), "5");
    assert_eq!(text(&mut s, PlayerNumber::Watched), "85");
    s.type_in(PlayerNumber::Seeders, "12");
    assert_eq!(s.saved().player.min_seeders, 12);
    s.type_in(PlayerNumber::Seeders, "lots");
    assert!(s.drawn("player-min-seeders-error").is_some());
    assert_eq!(s.saved().player.min_seeders, 12, "kept");
    s.type_in(PlayerNumber::Watched, "40");
    assert!(s.drawn("player-watched-at-error").is_some());
    assert_eq!(s.saved().player.watched_at, WatchedThreshold::DEFAULT);
    s.type_in(PlayerNumber::Watched, "90");
    assert!(s.drawn("player-watched-at-error").is_none());
    assert_eq!(s.saved().player.watched_at.permille(), 900);
    s.type_in(PlayerNumber::Seeders, "7");
    assert!(s.drawn("player-min-seeders-error").is_none());
    assert_eq!(s.saved().player.min_seeders, 7);
}

#[gpui::test]
fn language_chips_are_ordered_added_and_removed(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    // Nothing saved: the UI language's defaults show, and are not saved.
    assert!(s.drawn("player-sub-chip-0").is_some());
    assert!(s.drawn("player-sub-chip-1").is_none());
    assert!(
        s.drawn("player-sub-earlier-0").is_none(),
        "the first stays first"
    );
    assert_eq!(s.saved().player.subtitle_languages, None);
    let menu = s
        .player
        .read_with(s.cx, |p, _| p.add_menu(LangList::Subtitles).clone());
    let options = menu.read_with(s.cx, |m, _| m.options().len());
    assert_eq!(options, crate::settings::player::LANGUAGES.len() - 1);
    // The first one left to add is Japanese.
    menu.update(s.cx, |m, cx| m.pick(0, cx));
    s.cx.run_until_parked();
    assert_eq!(s.saved().player.subtitle_languages, Some(vec![EN, JA]));
    assert_eq!(menu.read_with(s.cx, |m, _| m.selected()), None);
    let options = menu.read_with(s.cx, |m, _| m.options().len());
    assert_eq!(
        options,
        crate::settings::player::LANGUAGES.len() - 2,
        "it left Add"
    );
    s.click("player-sub-earlier-1");
    assert_eq!(s.saved().player.subtitle_languages, Some(vec![JA, EN]));
    s.click("player-sub-remove-0");
    assert_eq!(s.saved().player.subtitle_languages, Some(vec![EN]));
    s.click("player-sub-remove-0");
    assert_eq!(s.saved().player.subtitle_languages, Some(Vec::new()));
    assert!(s.drawn("player-sub-chip-0").is_none());

    // Audio is a list of its own.
    assert!(s.drawn("player-audio-chip-0").is_some());
    s.click("player-audio-remove-0");
    assert_eq!(s.saved().player.audio_languages, Some(Vec::new()));
    assert_eq!(s.saved().player.subtitle_languages, Some(Vec::new()));
}

#[gpui::test]
fn a_chosen_mpv_is_saved_only_when_it_can_start(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    assert!(s.drawn("player-mpv-tag").is_some());
    let at = s.dir.path().join("mpv");
    // No check without the probe: nothing starts, nothing is saved.
    s.player.update(s.cx, |p, cx| p.use_mpv(&at, cx));
    s.cx.run_until_parked();
    assert_eq!(s.saved().player.mpv, None);

    let old = Version::new(0, 38, 0);
    let asked = s.set_probe(MpvState::TooOld {
        path: Some(at.clone()),
        version: old,
    });
    s.player.update(s.cx, |p, cx| p.use_mpv(&at, cx));
    s.cx.run_until_parked();
    assert_eq!(*asked.lock().unwrap(), [Some(at.clone())]);
    assert_eq!(s.saved().player.mpv, None, "too old: not saved");
    assert!(s.drawn("player-mpv-error").is_some());
    assert!(matches!(
        s.player.read_with(s.cx, |p, _| p.mpv_error().cloned()),
        Some(MpvState::TooOld { .. })
    ));

    let ready = MpvState::Ready {
        path: at.clone(),
        version: MIN_VERSION,
    };
    s.set_probe(ready.clone());
    s.player.update(s.cx, |p, cx| p.use_mpv(&at, cx));
    s.cx.run_until_parked();
    assert_eq!(s.saved().player.mpv, Some(at.clone()));
    assert!(s.drawn("player-mpv-error").is_none());
    assert_eq!(s.player.read_with(s.cx, PlayerView::mpv), ready);
    assert!(s.drawn("player-mpv-change").is_some());
    assert!(s.drawn("player-mpv-path").is_some());
}

/// An mpv that cannot be used is looked for again: "Check again" at
/// once, and the page shown once the last look is a few seconds old.
#[gpui::test]
fn an_mpv_that_cannot_be_used_is_looked_for_again(cx: &mut TestAppContext) {
    use crate::services::fake_player::{Looks, setup, take};
    let looks = Looks::new(false);
    let db = tempfile::tempdir().unwrap();
    let store = storage::Store::open(db.path().join("library.sqlite3")).unwrap();
    let mut events = None;
    let services = cx.new(|_| {
        let mut s = Services::detached();
        events = Some(s.fake_player_looks(store, &looks));
        s
    });
    let events = events.unwrap();
    services.update(cx, |s, _| s.start_playback(setup(true)));
    take(&services, &events, true, cx);
    let mut s = open_on(services.clone(), cx, 1280.0);
    assert_eq!(looks.setups().len(), 1, "shown right after a look: none");
    assert!(matches!(
        s.player.read_with(s.cx, PlayerView::mpv),
        MpvState::Refused {
            problem: FindError::NoVersion,
            ..
        }
    ));
    assert!(s.drawn("player-mpv-path").is_some(), "where it looked");

    s.click("player-mpv-check-again");
    assert_eq!(
        s.player.read_with(s.cx, PlayerView::mpv),
        MpvState::Checking
    );
    take(&services, &events, true, s.cx);
    assert_eq!(looks.setups().len(), 2);
    assert!(s.drawn("player-mpv-check-again").is_some(), "still refused");

    // Installed meanwhile: the page shown again finds it.
    looks.find(true);
    services.update(s.cx, |s, _| s.age_player_look());
    s.settings.update(s.cx, |v, cx| v.show(Section::Player, cx));
    take(&services, &events, true, s.cx);
    assert_eq!(looks.setups().len(), 3);
    assert!(s.player.read_with(s.cx, PlayerView::mpv).is_ready());
    assert!(s.drawn("player-mpv-check-again").is_none(), "ready");
}

#[gpui::test]
fn without_a_picker_the_path_is_typed(cx: &mut TestAppContext) {
    let mut s = open(cx, 1280.0);
    let shots = s.dir.path().join("Shots");
    std::fs::create_dir(&shots).unwrap();
    s.click("player-screenshots-change");
    assert!(s.cx.did_prompt_for_paths());
    let chosen = shots.clone();
    s.cx.simulate_path_prompt_response(move |o| {
        assert!(o.directories && !o.files && !o.multiple);
        Some(vec![chosen])
    });
    s.cx.run_until_parked();
    let shots = shots.canonicalize().unwrap();
    assert_eq!(s.saved().player.screenshots, Some(shots.clone()));

    s.player
        .update(s.cx, |p, cx| p.no_picker(PathChoice::Screenshots, cx));
    assert!(s.drawn("player-typed").is_some());
    let field = s.player.read_with(s.cx, |p, _| p.path_field().clone());
    field.update(s.cx, |f, cx| f.insert("relative/shots", cx));
    s.click("player-typed-use");
    assert_eq!(
        s.player.read_with(s.cx, |p, _| p.folder_error()),
        Some(FolderProblem::NotAbsolute)
    );
    assert!(s.drawn("player-screenshots-error").is_some());
    let other = s.dir.path().join("Other");
    std::fs::create_dir(&other).unwrap();
    field.update(s.cx, |f, cx| {
        f.clear(cx);
        f.insert(&other.display().to_string(), cx);
    });
    s.click("player-typed-use");
    assert_eq!(
        s.saved().player.screenshots,
        Some(other.canonicalize().unwrap())
    );
    assert!(s.drawn("player-typed").is_none());
    assert_eq!(s.player.read_with(s.cx, |p, _| p.typing()), None);

    // A folder mpv cannot be started with is refused, not saved. Unix
    // only: Windows names cannot hold a line break.
    #[cfg(unix)]
    {
        let odd = s.dir.path().join("Odd\nshots");
        std::fs::create_dir(&odd).unwrap();
        s.player.update(s.cx, |p, cx| p.use_screenshots(&odd, cx));
        assert_eq!(
            s.player.read_with(s.cx, |p, _| p.folder_error()),
            Some(FolderProblem::NotUtf8)
        );
        assert_eq!(
            s.saved().player.screenshots,
            Some(other.canonicalize().unwrap())
        );
    }

    // The mpv picker asks for a file.
    s.click("player-mpv-change");
    s.cx.simulate_path_prompt_response(|o| {
        assert!(o.files && !o.directories && !o.multiple);
        None
    });
    s.cx.run_until_parked();
}

#[gpui::test]
fn the_page_stays_inside_its_column_from_360_px(cx: &mut TestAppContext) {
    for width in [360.0, 2560.0] {
        let mut s = open(cx, width);
        let page = s.drawn("player").expect("drawn");
        assert!(page.size.width <= px(760.5), "{width}: {page:?}");
        for selector in [
            "player-mpv-change",
            "player-video-in-window",
            "player-video-separate",
            "player-sub",
            "player-quality-2160",
            "player-min-seeders",
            "player-keeps",
            "player-watched-at",
            "player-auto-next:true",
        ] {
            let b = s.drawn(selector).unwrap_or_else(|| panic!("{selector}"));
            assert!(
                b.left() >= page.left() - px(0.5) && b.right() <= page.right() + px(0.5),
                "{width}: {selector} {b:?} not in {page:?}"
            );
        }
    }
}

#[gpui::test]
fn the_mpv_needed_dialog_says_what_is_missing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Prefs::new(SettingsStore::memory()));
        cx.set_global(I18n::new("en"));
        cx.set_global(Theme::shelf_dark("sans-serif".into()));
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&events);
    let (dialog, cx) = cx.add_window_view(move |window, cx| {
        let dialog = cx.new(|cx| MpvNeeded::new(MpvState::Missing, window, cx));
        cx.subscribe(&dialog, move |_, _, e: &MpvNeededEvent, _| {
            log.lock().unwrap().push(*e);
        })
        .detach();
        Host(dialog)
    });
    let inner = dialog.read_with(cx, |h, _| h.0.clone());
    assert_eq!(inner.read_with(cx, |d, _| d.title()), "mpv-needed");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(cx.debug_bounds("mpv-needed-title").is_some());
    assert!(cx.debug_bounds("mpv-needed-tags").is_none(), "no tags");
    for selector in [
        "mpv-needed-close",
        "mpv-needed-check-again",
        "mpv-needed-settings",
    ] {
        let at = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(at.center(), Modifiers::none());
    }
    cx.simulate_keystrokes("escape");
    assert_eq!(
        *events.lock().unwrap(),
        [
            MpvNeededEvent::Close,
            MpvNeededEvent::CheckAgain,
            MpvNeededEvent::OpenSettings,
            MpvNeededEvent::Close
        ]
    );

    // While it looks, "Check again" waits.
    inner.update(cx, |d, cx| d.set_state(MpvState::Checking, cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    let at = cx.debug_bounds("mpv-needed-check-again").unwrap();
    cx.simulate_click(at.center(), Modifiers::none());
    assert_eq!(events.lock().unwrap().len(), 4, "nothing asked");

    let old = MpvState::TooOld {
        path: None,
        version: Version::new(0, 38, 0),
    };
    let newer = cx.update(|window, cx| cx.new(|cx| MpvNeeded::new(old, window, cx)));
    assert_eq!(newer.read_with(cx, |d, _| d.title()), "mpv-needed-newer");
    let unsafe_here = cx.update(|window, cx| {
        cx.new(|cx| MpvNeeded::new(MpvState::NoSandbox { path: None }, window, cx))
    });
    assert_eq!(
        unsafe_here.read_with(cx, |d, _| d.title()),
        "mpv-needed-sandbox"
    );
    dialog.update(cx, |h, cx| {
        h.0 = newer;
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert!(cx.debug_bounds("mpv-needed-tags").is_some());
}

/// A window root that shows a dialog.
struct Host(Entity<MpvNeeded>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}
