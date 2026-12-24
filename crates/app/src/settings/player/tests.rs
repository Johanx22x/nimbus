// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::settings::{Settings, SettingsStore};

const EN: Lang = Lang::plain(Language::English);
const JA: Lang = Lang::plain(Language::Japanese);
const ES: Lang = Lang::plain(Language::Spanish);
const LATINO: Lang = Lang::with(Language::Spanish, Variant::Latino);
const CASTELLANO: Lang = Lang::with(Language::Spanish, Variant::Castellano);

fn read(text: &str) -> PlayerSettings {
    toml::from_str::<Settings>(text).expect("parses").player
}

#[test]
fn defaults_follow_the_plan_and_the_ui_language() {
    let d = read("");
    assert_eq!(d, PlayerSettings::default());
    assert_eq!(d.mpv_path(), None);
    assert!(d.hwdec && !d.own_config && d.subtitles && d.auto_next);
    assert!(!d.always_choose);
    assert_eq!(d.watched_at, WatchedThreshold::DEFAULT);
    assert_eq!(d.quality, Resolution::P1080);
    assert_eq!(d.min_seeders, DEFAULT_MIN_SEEDERS);
    assert_eq!(d.audio_languages(), [JA]);
    // Nothing saved: the subtitles follow the UI language.
    assert_eq!(d.play_prefs("en"), PlayPrefs::for_ui_language("en"));
    assert_eq!(d.play_prefs("es-MX"), PlayPrefs::for_ui_language("es"));
    assert_eq!(d.subtitle_languages("es"), [LATINO, ES, EN]);
    if let Some(folder) = d.screenshot_folder() {
        assert!(
            folder.is_absolute() && folder.ends_with(product::NAME),
            "{folder:?}"
        );
    }
    // Nothing but the defaults is written for a fresh file.
    let text = toml::to_string(&Settings::default()).unwrap();
    assert!(!text.contains("subtitle_languages"), "{text}");
    assert!(!text.contains("mpv ="), "{text}");
    assert!(!text.contains("video"), "{text}");
}

#[test]
fn choices_round_trip_through_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let mut store = SettingsStore::load(path.clone());
    let chosen = PlayerSettings {
        mpv: Some(crate::test_paths::abs("/opt/player/bin/mpv")),
        hwdec: false,
        own_config: true,
        video: Some(VideoPlace::Separate),
        screenshots: Some(crate::test_paths::abs("/srv/shots")),
        subtitle_languages: Some(vec![CASTELLANO, EN]),
        audio_languages: Some(vec![LATINO, JA]),
        subtitles: false,
        watched_at: WatchedThreshold::from_permille(900).unwrap(),
        auto_next: false,
        quality: Resolution::P2160,
        min_seeders: 12,
        always_choose: true,
        volume: Some(35),
    };
    store.update(|s| s.player = chosen.clone());
    store.save().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let table: toml::Table = toml::from_str(&text).unwrap();
    let saved = &table["player"];
    assert_eq!(
        saved["subtitle_languages"],
        toml::Value::from(vec!["es-ES", "en"])
    );
    assert_eq!(
        saved["audio_languages"],
        toml::Value::from(vec!["es-419", "ja"])
    );
    assert_eq!(saved["watched_at"], toml::Value::from(0.9));
    assert_eq!(saved["quality"], toml::Value::from("2160p"));
    assert_eq!(saved["min_seeders"], toml::Value::from(12));
    assert_eq!(saved["video"], toml::Value::from("separate"));
    assert_eq!(saved["volume"], toml::Value::from(35));
    let back = SettingsStore::load(path).get().player.clone();
    assert_eq!(back, chosen);
    assert_eq!(
        back.mpv_path(),
        Some(crate::test_paths::abs("/opt/player/bin/mpv").as_path())
    );
    assert_eq!(
        back.screenshot_folder(),
        Some(crate::test_paths::abs("/srv/shots"))
    );
    assert_eq!(
        back.play_prefs("es"),
        PlayPrefs {
            subtitles: vec![CASTELLANO, EN],
            quality: Resolution::P2160,
            min_seeders: 12,
            always_choose: true,
        },
        "saved languages win over the UI language's"
    );
    // An empty list is kept: no preference, not the defaults.
    let none = PlayerSettings {
        subtitle_languages: Some(Vec::new()),
        ..PlayerSettings::default()
    };
    let text = toml::to_string(&Settings {
        player: none,
        ..Settings::default()
    })
    .unwrap();
    assert_eq!(read(&text).play_prefs("es").subtitles, Vec::<Lang>::new());
}

#[test]
fn broken_and_newer_values_read_as_their_defaults() {
    let broken = read(
        "[player]\nmpv = 3\nhwdec = \"yes\"\nown_config = 1\nscreenshots = []\n\
         subtitle_languages = \"en\"\naudio_languages = 5\nsubtitles = \"on\"\n\
         watched_at = \"most\"\nauto_next = 0\nquality = \"best\"\n\
         min_seeders = \"many\"\nalways_choose = \"no\"\nvideo = 3\nvolume = \"loud\"\n",
    );
    assert_eq!(broken, PlayerSettings::default());

    // Out of range: held to the range.
    let held = read("[player]\nwatched_at = 0.2\nmin_seeders = 1e9\nvolume = 400\n");
    assert_eq!(held.volume, Some(MAX_VOLUME));
    assert_eq!(read("[player]\nvolume = -3\n").volume, Some(0));
    assert_eq!(held.watched_at, WatchedThreshold::MIN);
    assert_eq!(held.min_seeders, MAX_MIN_SEEDERS);
    let held = read("[player]\nwatched_at = 4\nmin_seeders = -3\n");
    assert_eq!(held.watched_at, WatchedThreshold::MAX);
    assert_eq!(held.min_seeders, DEFAULT_MIN_SEEDERS);
    assert_eq!(
        read("[player]\nwatched_at = nan\n").watched_at,
        WatchedThreshold::DEFAULT
    );
    // Not a share at all: the default, not the nearest end.
    for infinite in ["inf", "-inf"] {
        assert_eq!(
            read(&format!("[player]\nwatched_at = {infinite}\n")).watched_at,
            WatchedThreshold::DEFAULT,
            "{infinite}"
        );
    }
    assert_eq!(
        read("[player]\nwatched_at = 0.7\n").watched_at.permille(),
        700
    );
    assert_eq!(read("[player]\nmin_seeders = 0\n").min_seeders, 0);
    assert_eq!(read("[player]\nmin_seeders = 7.4\n").min_seeders, 7);
    // A seeder count set past the cap in memory is held when used.
    let over = PlayerSettings {
        min_seeders: u32::MAX,
        ..PlayerSettings::default()
    };
    assert_eq!(over.play_prefs("en").min_seeders, MAX_MIN_SEEDERS);

    // Qualities: `720p`, `720`, `720P`; a height out of range is not one.
    for text in ["720p", "720", "720P", " 720p "] {
        let q = read(&format!("[player]\nquality = \"{text}\"\n")).quality;
        assert_eq!(q, Resolution::P720, "{text}");
    }
    assert_eq!(
        read("[player]\nquality = \"9000p\"\n").quality,
        Resolution::P1080
    );
    assert_eq!(
        read("[player]\nquality = \"p\"\n").quality,
        Resolution::P1080
    );

    // A language list keeps what it knows, in order, each once; one
    // a newer build wrote is left out, and so are words that are not
    // tags of a language offered.
    let langs = read(
        "[player]\nsubtitle_languages = [\"es-419\", \"xx-new\", 4, \"EN\", \"en\", \"raw\", \"Español\"]\n",
    );
    assert_eq!(langs.subtitle_languages, Some(vec![LATINO, EN, ES]));
    // A relative path is kept but not used.
    let relative = read("[player]\nmpv = \"bin/mpv\"\nscreenshots = \"shots\"\n");
    assert_eq!(relative.mpv_path(), None);
    assert_ne!(relative.screenshot_folder(), Some(PathBuf::from("shots")));
}

#[test]
fn where_video_plays_is_saved_only_once_chosen() {
    for (place, text) in [
        (VideoPlace::InWindow, "in-window"),
        (VideoPlace::Separate, "separate"),
    ] {
        let chosen = PlayerSettings {
            video: Some(place),
            ..PlayerSettings::default()
        };
        let file = toml::to_string(&Settings {
            player: chosen,
            ..Settings::default()
        })
        .unwrap();
        assert!(file.contains(&format!("video = \"{text}\"")), "{file}");
        assert_eq!(read(&file).video, Some(place), "{text}");
    }
    // Not chosen: the key is left out, and a file without it reads as
    // not chosen.
    let file = toml::to_string(&Settings::default()).unwrap();
    assert!(!file.contains("video"), "{file}");
    assert_eq!(read("[player]\nhwdec = false\n").video, None);
    // A place a newer build wrote, or a broken value, reads as not
    // chosen and leaves the rest readable.
    for broken in [
        "\"sideways\"",
        "\"In-Window\"",
        "\"\"",
        "true",
        "[\"separate\"]",
    ] {
        let read = read(&format!("[player]\nvideo = {broken}\nhwdec = false\n"));
        assert_eq!(read.video, None, "{broken}");
        assert!(!read.hwdec, "{broken}: the rest is still read");
    }
}

#[test]
fn every_offered_language_has_a_tag_that_reads_back() {
    for lang in LANGUAGES {
        let tag = lang_tag(lang).unwrap_or_else(|| panic!("{lang:?} has no tag"));
        assert_eq!(languages::from_tag(tag), Some(lang), "{tag}");
    }
    assert_eq!(lang_tag(Lang::plain(Language::Raw)), None);
    assert_eq!(
        lang_tag(Lang::with(Language::English, Variant::Latino)),
        None
    );
    // Defaults are among the offered ones, so the lists can show them.
    for ui in ["en", "es"] {
        for lang in PlayPrefs::for_ui_language(ui).subtitles {
            assert!(LANGUAGES.contains(&lang), "{lang:?}");
        }
    }
    assert!(DEFAULT_AUDIO.iter().all(|l| LANGUAGES.contains(l)));
}

#[test]
fn language_lists_are_edited_in_place() {
    let list = [LATINO, ES, EN];
    assert_eq!(edit_langs(&list, LangEdit::Add(JA)), [LATINO, ES, EN, JA]);
    assert_eq!(edit_langs(&list, LangEdit::Add(ES)), list, "each once");
    assert_eq!(edit_langs(&list, LangEdit::Remove(1)), [LATINO, EN]);
    assert_eq!(edit_langs(&list, LangEdit::Remove(0)), [ES, EN]);
    assert_eq!(edit_langs(&list, LangEdit::Remove(2)), [LATINO, ES]);
    assert_eq!(edit_langs(&list, LangEdit::Remove(3)), list);
    assert_eq!(edit_langs(&list, LangEdit::Earlier(2)), [LATINO, EN, ES]);
    assert_eq!(edit_langs(&list, LangEdit::Earlier(1)), [ES, LATINO, EN]);
    assert_eq!(edit_langs(&list, LangEdit::Earlier(0)), list);
    assert_eq!(edit_langs(&list, LangEdit::Earlier(3)), list);
    assert_eq!(edit_langs(&[], LangEdit::Add(EN)), [EN]);

    let left = addable(&list);
    assert_eq!(left.len(), LANGUAGES.len() - 3);
    assert!(left.iter().all(|l| !list.contains(l)));
    assert_eq!(left[0], JA, "in the offered order");
    assert_eq!(addable(&LANGUAGES), []);
    assert_eq!(addable(&[]), LANGUAGES);
}

/// mpv is never started with a screenshot folder the launcher refuses
/// (`player::process`: UTF-8, no control characters, at most 1024
/// bytes), or every Play would fail: such a folder reads as unset.
#[test]
fn a_screenshot_folder_mpv_cannot_take_reads_as_the_default() {
    let default = PlayerSettings::default().screenshot_folder();
    for bad in [
        "/srv/shots\nmore".to_owned(),
        "/srv/sh\u{7}ots".to_owned(),
        format!("/srv/{}", "a".repeat(1100)),
    ] {
        let s = PlayerSettings {
            screenshots: Some(crate::test_paths::abs(&bad)),
            ..PlayerSettings::default()
        };
        assert_eq!(s.screenshot_folder(), default, "{bad:?}");
    }
    let fine = PlayerSettings {
        screenshots: Some(crate::test_paths::abs("/srv/shots de días")),
        ..PlayerSettings::default()
    };
    assert_eq!(
        fine.screenshot_folder(),
        Some(crate::test_paths::abs("/srv/shots de días"))
    );
}

/// A list holding only languages this build does not know (a newer
/// build's, or a hand edit's) reads as none saved, so the defaults
/// apply, not as "no preference"; a list saved empty stays empty.
#[test]
fn a_list_of_only_unknown_languages_reads_as_none_saved() {
    let unknown = read(
        "[player]\nsubtitle_languages = [\"xx-new\", 4]\naudio_languages = [\"zz-new\", \"raw\"]\n",
    );
    assert_eq!(unknown.subtitle_languages, None);
    assert_eq!(unknown.audio_languages, None);
    assert_eq!(unknown.subtitle_languages("es"), [LATINO, ES, EN]);
    assert_eq!(unknown.audio_languages(), [JA]);
    let empty = read("[player]\nsubtitle_languages = []\n");
    assert_eq!(empty.subtitle_languages, Some(Vec::new()));
}

/// Playback gets the watched share, the next episode, the languages and
/// subtitles on or off as saved, the subtitle languages following the
/// UI language until they are set.
#[test]
fn playback_takes_what_is_saved() {
    let saved = read(
        "[player]\nwatched_at = 0.7\nauto_next = false\nsubtitles = false\n\
         audio_languages = [\"en\"]\nsubtitle_languages = [\"pt-BR\"]\n",
    );
    let p = saved.play_settings("es");
    assert_eq!(
        p.watched_at,
        domain::episode::WatchedThreshold::new(0.7).unwrap()
    );
    assert!(!p.auto_next);
    assert!(!p.subtitles_on);
    assert_eq!(p.audio, vec![parser::languages::from_tag("en").unwrap()]);
    assert_eq!(
        p.subtitles,
        vec![parser::languages::from_tag("pt-BR").unwrap()]
    );
    let defaults = read("").play_settings("es");
    assert!(defaults.auto_next && defaults.subtitles_on);
    assert_eq!(
        defaults.subtitles,
        PlayPrefs::for_ui_language("es").subtitles
    );
    assert_eq!(defaults.audio, read("").audio_languages());
}
