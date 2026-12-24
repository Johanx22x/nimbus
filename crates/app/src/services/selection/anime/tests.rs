// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use domain::episode::EpisodeRange;
use parser::{
    episode_match::{EntryHoldings, Span},
    languages::Variant,
    release::Language,
};
use proptest::prelude::*;
use tracker::MediaFormat;

use super::*;
use crate::services::{anime::tests::fake_chain, downloads::tests::torrent_bytes};

const SEASON_1: RemoteId = RemoteId(1);
const SEASON_2: RemoteId = RemoteId(2);

fn metainfo(name: &str, files: &[(&str, usize)]) -> Metainfo {
    Metainfo::from_torrent(&torrent_bytes(name, files, 1)).unwrap()
}

/// Season 1 (12 episodes, finished), then season 2 (12, finished).
fn on(target: RemoteId) -> Episodes {
    let chain = fake_chain(&[(1, Some(12), true), (2, Some(12), true)]);
    Episodes::new(target, Some(MediaFormat::Tv), None, Some(&chain))
}

fn ep(n: u32) -> EpisodeNumber {
    EpisodeNumber::whole(n).unwrap()
}

/// The user has episodes `owned` of season 1 and watched 1 to `watched`.
fn have(owned: &[u32], watched: u32) -> AnimeHoldings {
    AnimeHoldings {
        entries: vec![(
            SEASON_1,
            EntryHoldings {
                owned: owned.iter().map(|&n| ep(n)).collect(),
                watched,
            },
        )],
        positions: std::collections::BTreeMap::new(),
    }
}

fn context<'a>(episodes: &'a Episodes, have: &'a AnimeHoldings) -> Context<'a> {
    Context {
        episodes,
        have,
        release: None,
    }
}

fn chosen(c: &AnimeChoice) -> Vec<bool> {
    (0..c.videos().len()).map(|i| c.is_chosen(i)).collect()
}

fn batch() -> Metainfo {
    metainfo(
        "[Example Subs] Example Anime (01-12) [BD 1080p] [Batch]",
        &[
            ("Example Anime - 03.mkv", 1400),
            ("Example Anime - 05.mkv", 1400),
            ("Example Anime - 05.en.ass", 52),
            ("Example Anime - 05.es-419.ass", 49),
            ("Example Anime - 05.es.mka", 210),
            ("Example Anime - 06.mkv", 1400),
            ("Example Anime - 06.en.ass", 50),
            ("Fonts/Example Sans.ttf", 7),
            ("Fonts/Example Serif.OTF", 7),
            ("Example Anime - NCOP.avi", 90),
            ("Extras/readme.txt", 2),
            ("Subs/Orphan.ass", 3),
        ],
    )
}

#[test]
fn download_preselects_what_the_library_lacks_with_companions_nested() {
    let m = batch();
    let (episodes, have) = (on(SEASON_1), have(&[3], 2));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.mode(), Mode::Download);
    let names: Vec<&str> = c.videos().iter().map(|v| v.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Example Anime - 03.mkv",
            "Example Anime - 05.mkv",
            "Example Anime - 06.mkv"
        ]
    );
    // Episode 3 is on disk, unticked.
    assert_eq!(chosen(&c), [false, true, true]);
    assert_eq!(c.videos()[0].status, Status::Owned);
    assert_eq!(c.videos()[1].status, Status::New);
    assert_eq!(c.videos()[1].episode_of(SEASON_1), Some(ep(5)));
    // Companions follow their video, with role and language.
    let five = &c.videos()[1];
    let rows: Vec<(CompanionRole, Option<&str>, Option<Lang>)> = five
        .companions
        .iter()
        .map(|c| (c.role, c.tag.as_deref(), c.language))
        .collect();
    let latino = Lang {
        language: Language::Spanish,
        variant: Some(Variant::Latino),
    };
    assert_eq!(
        rows,
        [
            (
                CompanionRole::Subtitle,
                Some("en"),
                Some(Lang::plain(Language::English))
            ),
            (CompanionRole::Subtitle, Some("es-419"), Some(latino)),
            (
                CompanionRole::Audio,
                Some("es"),
                Some(Lang::plain(Language::Spanish))
            ),
        ]
    );
    assert_eq!(c.videos()[2].companions.len(), 1);
    // Fonts are one unit, fetched with any video.
    let fonts = c.fonts().unwrap();
    assert_eq!(
        (fonts.files.as_slice(), fonts.size),
        ([7, 8].as_slice(), 14)
    );
    assert!(c.fonts_chosen());
    // What M3 does not play is listed, never chosen.
    let other: Vec<(&str, Why, Option<Kind>)> = c
        .unplayable()
        .iter()
        .map(|u| (u.name.as_str(), u.why, u.kind))
        .collect();
    assert_eq!(
        other,
        [
            (
                "Example Anime - NCOP.avi",
                Why::Container,
                Some(Kind::CreditlessOpening)
            ),
            ("Extras/readme.txt", Why::Other, None),
            ("Subs/Orphan.ass", Why::Unpaired, None),
        ]
    );
    // "2 episodes · size": the videos, their companions and the fonts.
    assert_eq!(c.count(), 2);
    assert_eq!(c.bytes(), 1400 + 52 + 49 + 210 + 1400 + 50 + 14);
    assert_eq!(c.files(), [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn download_selection_changes_with_the_fonts_following() {
    let m = batch();
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let mut c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(chosen(&c), [true, true, true]);
    c.none();
    assert_eq!((c.count(), c.bytes()), (0, 0));
    assert!(!c.fonts_chosen());
    assert_eq!(c.files().len(), 0);
    assert!(c.toggle(0));
    assert!(c.fonts_chosen());
    assert_eq!(c.files(), [0, 7, 8]);
    assert_eq!(c.bytes(), 1400 + 14);
    assert!(!c.set(0, true), "already chosen");
    assert!(!c.set(9, true), "no such video");
    assert!(c.set(0, false));
    c.all();
    assert_eq!(c.count(), 3);
    assert_eq!(c.chosen_video().map(|v| v.file), Some(0));
}

#[test]
fn play_is_a_single_choice_of_one_video_with_its_companions() {
    let m = batch();
    let (episodes, have) = (on(SEASON_1), have(&[3], 4));
    let c = AnimeChoice::play(&m, context(&episodes, &have), Some(ep(6)));
    assert_eq!(c.mode(), Mode::Play);
    assert_eq!(chosen(&c), [false, false, true]);
    assert_eq!(c.files(), [5, 6, 7, 8]);
    assert_eq!(c.bytes(), 1400 + 50 + 14);
    // Without a wanted episode: the next one to watch.
    let mut c = AnimeChoice::play(&m, context(&episodes, &have), None);
    assert_eq!(chosen(&c), [false, true, false]);
    assert!(c.videos()[1].next && !c.videos()[2].next);
    assert_eq!(c.videos()[0].status, Status::Watched);
    // A wanted episode the torrent lacks falls back the same way.
    let other = AnimeChoice::play(&m, context(&episodes, &have), Some(ep(11)));
    assert_eq!(chosen(&other), [false, true, false]);
    // Radio buttons: choosing one leaves the other out; none can be
    // left out; all and none change nothing.
    assert!(c.set(2, true));
    assert_eq!(chosen(&c), [false, false, true]);
    assert!(!c.set(2, false));
    assert!(!c.toggle(2));
    assert!(c.toggle(0));
    assert_eq!(chosen(&c), [true, false, false]);
    c.all();
    c.none();
    assert_eq!(c.count(), 1);
    assert_eq!(c.chosen_video().unwrap().episode(), Some((SEASON_1, ep(3))));
}

#[test]
fn play_without_progress_starts_at_the_first_not_had() {
    let m = batch();
    let (episodes, have) = (on(SEASON_1), have(&[3, 5], 0));
    let c = AnimeChoice::play(&m, context(&episodes, &have), None);
    assert_eq!(chosen(&c), [false, false, true]);
    // Everything had: the first video.
    let all = self::have(&[3, 5, 6], 0);
    let c = AnimeChoice::play(&m, context(&episodes, &all), None);
    assert_eq!(chosen(&c), [true, false, false]);
    // No video at all: nothing to play.
    let empty = metainfo("Example Anime", &[("readme.txt", 1)]);
    let c = AnimeChoice::play(&empty, context(&episodes, &all), None);
    assert_eq!((c.count(), c.files().len()), (0, 0));
    assert!(c.chosen_video().is_none());
}

#[test]
fn play_takes_the_highest_version_of_the_episode() {
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime - 01.mkv", 10),
            ("Example Anime - 02.mkv", 10),
            ("Example Anime - 02v3.mkv", 10),
            ("Example Anime - 02v2.mkv", 10),
        ],
    );
    let (episodes, have) = (on(SEASON_1), have(&[], 1));
    let wanted = AnimeChoice::play(&m, context(&episodes, &have), Some(ep(2)));
    assert_eq!(chosen(&wanted), [false, false, true, false]);
    // The next one to watch, too.
    let next = AnimeChoice::play(&m, context(&episodes, &have), None);
    assert_eq!(chosen(&next), [false, false, true, false]);
}

#[test]
fn one_copy_per_episode_the_highest_version_and_no_openings() {
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime - 01.mkv", 10),
            ("Example Anime - 01v2.mkv", 10),
            ("Example Anime - 02v2.mkv", 10),
            ("Example Anime - 02.mkv", 10),
            ("Example Anime - NCOP1.mkv", 10),
            ("Example Anime - SP1.mkv", 10),
            ("Example Anime - Notes.mkv", 10),
        ],
    );
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    // The special has no entry of its kind and the notes no number: they
    // cannot be placed, and are taken.
    assert_eq!(chosen(&c), [false, true, true, false, false, true, true]);
    assert_eq!(c.videos()[4].kind, Kind::CreditlessOpening);
    assert_eq!(c.videos()[1].version, 2);
    assert!(c.videos()[5].reading.is_none());
}

#[test]
fn the_torrents_folders_give_the_season() {
    let m = metainfo(
        "[Example Subs] Example Anime S2 (01-12)",
        &[
            ("Example Anime - 01.mkv", 10),
            ("Example Anime - 02.mkv", 10),
        ],
    );
    let mut have = have(&[], 0);
    have.entries.push((
        SEASON_2,
        EntryHoldings {
            owned: [ep(1)].into(),
            watched: 0,
        },
    ));
    for page in [SEASON_1, SEASON_2] {
        let episodes = on(page);
        let c = AnimeChoice::download(&m, context(&episodes, &have));
        assert_eq!(c.videos()[0].season, Some(Season::new(2)));
        assert_eq!(c.videos()[0].episode(), Some((SEASON_2, ep(1))));
        assert_eq!(chosen(&c), [false, true], "season 2's episode 1 is on disk");
    }
    // A season folder inside the torrent.
    let m = metainfo("Example Anime", &[("Season 2/Example Anime - 03.mkv", 10)]);
    let episodes = on(SEASON_1);
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.videos()[0].episode(), Some((SEASON_2, ep(3))));
}

fn span(entry: RemoteId, season: u32, lo: u32, hi: u32) -> Coverage<RemoteId> {
    Coverage::Episodes(vec![Span {
        entry,
        season: Some(Season::new(season)),
        episodes: EpisodeRange::new(ep(lo), ep(hi)).unwrap(),
    }])
}

#[test]
fn files_follow_the_reading_chosen_for_the_release() {
    let m = metainfo(
        "[Example Subs] Example Anime (01-02)",
        &[
            ("Example Anime - 01.mkv", 10),
            ("Example Anime - 02.mkv", 10),
        ],
    );
    let have = have(&[], 0);
    // On the second season's page, `- 01` is its own episode 1 or the
    // first season's: the release's reading decides.
    let episodes = on(SEASON_2);
    let own = span(SEASON_2, 2, 1, 2);
    let first = span(SEASON_1, 1, 1, 2);
    for (release, entry) in [(&own, SEASON_2), (&first, SEASON_1)] {
        let c = AnimeChoice::download(
            &m,
            Context {
                episodes: &episodes,
                have: &have,
                release: Some(release),
            },
        );
        assert_eq!(c.videos()[1].episode(), Some((entry, ep(2))));
    }
    // On the first season's page, a batch the user read as season 2 has
    // its files read in season 2 as well.
    let episodes = on(SEASON_1);
    let c = AnimeChoice::download(
        &m,
        Context {
            episodes: &episodes,
            have: &have,
            release: Some(&own),
        },
    );
    assert_eq!(c.videos()[0].episode(), Some((SEASON_2, ep(1))));
    // With no reading given, the matcher's first.
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.videos()[0].episode(), Some((SEASON_1, ep(1))));
}

#[test]
fn companions_the_scanner_would_skip_are_not_playable() {
    let mut files: Vec<(String, usize)> = vec![
        ("Example Anime - 01.mkv".into(), 10),
        ("Example Anime - 01.empty.ass".into(), 0),
        (".hidden.mkv".into(), 10),
        ("Example Anime - 02.mkv.part".into(), 10),
    ];
    for i in 0..=MAX_COMPANIONS {
        files.push((format!("Example Anime - 01.s{i:02}.ass"), 1));
    }
    let refs: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let m = metainfo("Example Anime", &refs);
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.videos().len(), 1);
    assert_eq!(c.videos()[0].companions.len(), MAX_COMPANIONS);
    let why: Vec<Why> = c.unplayable().iter().map(|u| u.why).collect();
    assert_eq!(why, [Why::Skipped, Why::Hidden, Why::Hidden, Why::Skipped]);
    // Labels are what the name says besides the language.
    assert_eq!(c.videos()[0].companions[0].label.as_deref(), Some("s00"));
}

#[test]
fn the_cap_keeps_subtitles_before_audio_as_the_scanner_does() {
    // The scanner pairs every subtitle file, then the audio files: past
    // the cap, the audio is what it leaves out, wherever the torrent
    // lists it.
    let mut files: Vec<(String, usize)> = vec![
        ("Example Anime - 01.mkv".into(), 10),
        ("Example Anime - 01.ja.mka".into(), 5),
    ];
    for i in 0..MAX_COMPANIONS {
        files.push((format!("Example Anime - 01.s{i:02}.ass"), 1));
    }
    let refs: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
    let m = metainfo("Example Anime", &refs);
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    let v = &c.videos()[0];
    assert_eq!(v.companions.len(), MAX_COMPANIONS);
    assert!(
        v.companions
            .iter()
            .all(|c| c.role == CompanionRole::Subtitle),
        "{:?}",
        v.companions
    );
    assert_eq!(c.unplayable().len(), 1);
    assert_eq!(
        (c.unplayable()[0].file, c.unplayable()[0].why),
        (1, Why::Skipped)
    );
    // Still in the torrent's order.
    assert!(v.companions.windows(2).all(|w| w[0].file < w[1].file));
}

#[test]
fn names_are_shown_on_one_line() {
    let mut m = metainfo("Example Anime", &[("a.mkv", 10), ("a.en.ass", 1)]);
    m.files[0].path = vec!["Example\u{200b} Anime\n - 01.mkv".to_owned()];
    m.files[1].path = vec!["Example\u{200b} Anime\n - 01.en.ass".to_owned()];
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.videos()[0].name, "Example Anime - 01.mkv");
    assert_eq!(
        c.videos()[0].companions[0].name,
        "Example Anime - 01.en.ass"
    );
}

#[test]
fn thousands_of_files_are_chosen_quickly() {
    let names: Vec<String> = (0..2500)
        .flat_map(|i| {
            [
                format!("Episode {i:04}/Example Anime - {i:04}.mkv"),
                format!("Episode {i:04}/Example Anime - {i:04}.en.ass"),
            ]
        })
        .collect();
    let files: Vec<(&str, usize)> = names.iter().map(|n| (n.as_str(), 1)).collect();
    let m = metainfo("Example Anime", &files);
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let started = std::time::Instant::now();
    let mut c = AnimeChoice::download(&m, context(&episodes, &have));
    assert_eq!(c.videos().len(), 2500);
    assert!(c.videos().iter().all(|v| v.companions.len() == 1));
    c.none();
    c.all();
    for i in 0..2500 {
        c.toggle(i);
    }
    assert_eq!(c.count(), 0);
    c.all();
    assert_eq!(c.files().len(), 5000);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn copies_ranges_fonts_and_caps_at_their_edges() {
    let files = [
        ("Example Anime - 03.mkv", 10),
        ("Copy/Example Anime - 03.mkv", 10),
        ("Example Anime - 04-05.mkv", 10),
        ("cover.jpg", 10),
        (
            "Example Anime - 03.full.ass",
            usize::try_from(MAX_SUBTITLE_BYTES).unwrap(),
        ),
        (
            "Example Anime - 03.over.ass",
            usize::try_from(MAX_SUBTITLE_BYTES).unwrap() + 1,
        ),
    ];
    let m = metainfo("Example Anime", &files);
    let (episodes, have) = (on(SEASON_1), have(&[], 0));
    let c = AnimeChoice::download(&m, context(&episodes, &have));
    // Two copies of one version: the first.
    assert_eq!(chosen(&c), [true, false, true]);
    // A range file is no one episode.
    assert_eq!(c.videos()[2].episode(), None);
    assert_eq!(c.videos()[2].episode_of(SEASON_1), None);
    assert_eq!(c.videos()[0].episode_of(SEASON_2), None, "another entry");
    // Artwork is no font.
    assert!(c.fonts().is_none());
    // A subtitle at the cap is kept; one byte more is not.
    let names: Vec<&str> = c.videos()[0]
        .companions
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["Example Anime - 03.full.ass"]);
    let why: Vec<(&str, Why)> = c
        .unplayable()
        .iter()
        .map(|u| (u.name.as_str(), u.why))
        .collect();
    assert_eq!(
        why,
        [
            ("cover.jpg", Why::Other),
            ("Example Anime - 03.over.ass", Why::Skipped)
        ]
    );
}

/// A file name of one of the kinds a torrent holds.
fn file_name() -> impl Strategy<Value = String> {
    (
        0usize..3,
        1u32..6,
        prop_oneof![
            Just("mkv"),
            Just("mp4"),
            Just("en.ass"),
            Just("es-419.srt"),
            Just("mka"),
            Just("ttf"),
            Just("avi"),
            Just("txt"),
        ],
    )
        .prop_map(|(dir, n, ext)| {
            let folder = ["", "Season 2/", "Subs/"][dir];
            format!("{folder}Example Anime - {n:02}.{ext}")
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Every file lands in one place; what is fetched is what is counted;
    /// a download never starts with what the user has, and play holds
    /// one video at most.
    #[test]
    fn every_file_lands_once_and_sizes_add_up(
        names in proptest::collection::vec(file_name(), 1..24),
        owned in proptest::collection::btree_set(1u32..6, 0..4),
        flips in proptest::collection::vec(0usize..24, 0..12),
    ) {
        let mut seen = std::collections::HashSet::new();
        let files: Vec<(String, usize)> = names
            .into_iter()
            .filter(|n| seen.insert(n.clone()))
            .enumerate()
            .map(|(i, n)| (n, i + 1))
            .collect();
        let refs: Vec<(&str, usize)> = files.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let m = metainfo("Example Anime", &refs);
        let owned: Vec<u32> = owned.into_iter().collect();
        let (episodes, have) = (on(SEASON_1), have(&owned, 0));
        for mode in [Mode::Download, Mode::Play] {
            let mut c = match mode {
                Mode::Download => AnimeChoice::download(&m, context(&episodes, &have)),
                Mode::Play => AnimeChoice::play(&m, context(&episodes, &have), None),
            };
            let mut places = vec![0u8; m.files.len()];
            for v in c.videos() {
                places[v.file] += 1;
                for comp in &v.companions {
                    places[comp.file] += 1;
                }
            }
            for f in c.fonts().map_or_default(|f| f.files.clone()) {
                places[f] += 1;
            }
            for u in c.unplayable() {
                places[u.file] += 1;
            }
            prop_assert!(places.iter().all(|p| *p == 1), "{places:?}");
            if mode == Mode::Download {
                for (i, v) in c.videos().iter().enumerate() {
                    prop_assert!(!(c.is_chosen(i) && v.had()));
                }
            } else {
                prop_assert_eq!(c.count(), usize::from(!c.videos().is_empty()));
            }
            for f in &flips {
                c.toggle(*f);
            }
            let fetched = c.files();
            prop_assert!(fetched.windows(2).all(|w| w[0] < w[1]));
            let size: u64 = fetched.iter().map(|&i| m.files[i].length).sum();
            prop_assert_eq!(size, c.bytes());
            if mode == Mode::Play {
                prop_assert!(c.count() <= 1);
            }
        }
    }
}

#[test]
fn the_records_carry_the_matched_numbers_and_the_companions_videos() {
    // `- 15` on the second season's page maps to its episode 3: the
    // record says season 2, episode 3, so placement names it so.
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime - 15.mkv", 1400),
            ("Example Anime - 15.en.ass", 52),
            ("Example Anime - 15.es.mka", 210),
            ("Example Anime - 16.mkv", 1400),
            ("Fonts/Example Sans.ttf", 7),
            ("notes.txt", 2),
        ],
    );
    let on = on(SEASON_2);
    let have = AnimeHoldings::default();
    let mut c = AnimeChoice::download(&m, context(&on, &have));
    c.set(1, false);
    let records = c.records();
    let video = |season, n| AnimeFile {
        role: FileRole::Video,
        companion_of: None,
        season: Some(Season::new(season)),
        episodes: Some(EpisodeRange::single(ep(n))),
    };
    let beside = |role| AnimeFile {
        role,
        companion_of: Some(0),
        season: None,
        episodes: None,
    };
    assert_eq!(
        records.into_iter().collect::<Vec<_>>(),
        [
            (0, video(2, 3)),
            (1, beside(FileRole::Subtitle)),
            (2, beside(FileRole::Audio)),
            (
                4,
                AnimeFile {
                    role: FileRole::Font,
                    companion_of: None,
                    season: None,
                    episodes: None,
                }
            ),
        ]
    );
    // Every file recorded is one fetched.
    assert_eq!(c.files(), [0, 1, 2, 4]);
    // Nothing chosen: nothing recorded, the fonts neither.
    c.none();
    assert!(c.records().is_empty());
}

/// A batch of two seasons picked from the first season's page: each
/// video is recorded as an episode of its own season's entry, so the
/// same number in both is never one episode.
#[test]
fn each_video_names_the_entry_it_is_an_episode_of() {
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime S01E04.mkv", 1400),
            ("Example Anime S02E04.mkv", 1400),
            ("Example Anime S01E11-S02E02.mkv", 1400),
            ("Example Anime - NCOP.mkv", 90),
        ],
    );
    let on = on(SEASON_1);
    let have = AnimeHoldings::default();
    let mut c = AnimeChoice::download(&m, context(&on, &have));
    c.all();
    let file = |name: &str| {
        c.videos()
            .iter()
            .find(|v| v.name.contains(name))
            .map(|v| v.file)
            .unwrap()
    };
    let entries = c.entries();
    assert_eq!(entries.get(&file("S01E04")), Some(&SEASON_1));
    assert_eq!(entries.get(&file("S02E04")), Some(&SEASON_2));
    assert_eq!(entries.get(&file("S01E11")), None, "across entries");
    assert_eq!(entries.get(&file("NCOP")), None, "an extra");
    c.none();
    assert_eq!(c.entries(), BTreeMap::new(), "only the videos chosen");
}

/// With no chain to place season numbers on, every video reads as the
/// page's own entry: none is named, so a reading that cannot tell the
/// seasons apart never files the second season's episode 4 under the
/// first, nor replaces an entry recorded on a known chain.
#[test]
fn no_entry_is_named_without_a_chain_to_place_it_on() {
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime S01E04.mkv", 1400),
            ("Example Anime S02E04.mkv", 1400),
        ],
    );
    let have = AnimeHoldings::default();
    for target in [SEASON_1, SEASON_2] {
        let unknown = Episodes::new(target, Some(MediaFormat::Tv), None, None);
        let mut c = AnimeChoice::download(&m, context(&unknown, &have));
        c.all();
        assert_eq!(c.videos().len(), 2);
        assert_eq!(c.entries(), BTreeMap::new(), "from {target:?}'s page");
    }
    let cut = fake_chain(&[(2, Some(12), true)]);
    let cut = Episodes::new(
        SEASON_2,
        Some(MediaFormat::Tv),
        None,
        Some(&tracker::SeasonChain {
            cut_before: true,
            ..cut
        }),
    );
    let mut c = AnimeChoice::download(&m, context(&cut, &have));
    c.all();
    assert_eq!(c.entries(), BTreeMap::new(), "a chain cut before its start");
}

#[test]
fn a_video_read_across_entries_or_as_an_extra_keeps_its_own_season() {
    let m = metainfo(
        "Example Anime",
        &[
            ("Example Anime S01E11-S02E02.mkv", 1400),
            ("Example Anime - NCOP.mkv", 90),
        ],
    );
    let on = on(SEASON_1);
    let have = AnimeHoldings::default();
    let mut c = AnimeChoice::download(&m, context(&on, &have));
    c.all();
    let records = c.records();
    for (i, v) in c.videos().iter().enumerate() {
        let r = records[&v.file];
        assert_eq!(r.role, FileRole::Video);
        assert_eq!(r.season, v.season, "{i}");
        let one_span = matches!(&v.reading, Some(Coverage::Episodes(s)) if s.len() == 1);
        assert_eq!(r.episodes.is_some(), one_span, "{i}: {:?}", v.reading);
    }
}

#[test]
fn play_streams_the_chosen_video_with_its_companions_and_the_fonts() {
    let on = on(SEASON_1);
    let have = have(&[3], 4);
    let mut c = AnimeChoice::play(&batch(), context(&on, &have), Some(ep(5)));
    let s = c.stream_files(SEASON_1).unwrap();
    assert_eq!(s.video, 1);
    assert_eq!(s.episode, Some(ep(5)));
    assert_eq!(
        s.companions.iter().map(|c| c.file).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(s.fonts, [7, 8]);
    // On another entry's page the episode is none of its own.
    assert_eq!(c.stream_files(SEASON_2).unwrap().episode, None);
    assert!(c.set(2, true));
    let s = c.stream_files(SEASON_1).unwrap();
    assert_eq!((s.video, s.episode), (5, Some(ep(6))));
    // A torrent with no fonts streams none.
    let plain = metainfo("Example Anime", &[("Example Anime - 02.mkv", 1400)]);
    let c = AnimeChoice::play(&plain, context(&on, &have), None);
    assert_eq!(c.stream_files(SEASON_1).unwrap().fonts, Vec::<usize>::new());
    // Nothing to play: nothing streams.
    let none = metainfo("Example Anime", &[("notes.txt", 2)]);
    let c = AnimeChoice::play(&none, context(&on, &have), None);
    assert_eq!(c.stream_files(SEASON_1), None);
}
