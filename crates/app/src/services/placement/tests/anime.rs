// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime placement on a temporary anime folder and database, with media
//! generated here: headers that sniff as Matroska or MP4, subtitles and
//! fonts made of fictional text, nothing real.

use std::os::unix::fs::symlink;

use domain::download::{AnimeFile, FileRole};
use domain::episode::{EpisodeNumber, EpisodeRange, PlaybackPosition, Season, Watched};
use domain::library::Number;
use domain::playback::EpisodeProgress;

use super::*;
use crate::services::placement::anime::MAX_FONT_BYTES;
use crate::services::scan::video::{self, MAX_SUBTITLE_BYTES};

/// What a file of a test anime torrent holds.
enum Media {
    /// A Matroska header and some bytes of its own.
    Mkv,
    /// An MP4 header and some bytes of its own.
    Mp4,
    Ass,
    Srt,
    /// Matroska audio.
    Mka,
    /// A TrueType header and some bytes.
    Font,
    Bytes(&'static [u8]),
    /// These bytes, then a hole up to the size given.
    Sparse(&'static Media, u64),
}

fn media(m: &Media, seed: usize) -> Vec<u8> {
    let mut out = match m {
        Media::Mkv | Media::Mka => video::tests::mkv(),
        Media::Mp4 => video::tests::mp4(),
        Media::Ass => b"[Script Info]\nTitle: Example Anime\n\n[Events]\n".to_vec(),
        Media::Srt => b"1\n00:00:01,000 --> 00:00:02,000\nExample line\n".to_vec(),
        Media::Font => vec![0, 1, 0, 0],
        Media::Bytes(b) => return b.to_vec(),
        Media::Sparse(inner, _) => return media(inner, seed),
    };
    out.extend(format!("\nfile {seed:04}\n").bytes());
    out
}

/// The role a file of that name has in a torrent, as a start records it.
fn role(path: &str) -> FileRole {
    match path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) {
        Some(e) if ["mkv", "mp4", "m4v", "webm"].contains(&e.as_str()) => FileRole::Video,
        Some(e) if ["ass", "ssa", "srt", "vtt"].contains(&e.as_str()) => FileRole::Subtitle,
        Some(e) if e == "mka" => FileRole::Audio,
        Some(e) if ["ttf", "otf", "ttc"].contains(&e.as_str()) => FileRole::Font,
        _ => FileRole::Other,
    }
}

fn episodes(from: u32, to: u32) -> Option<EpisodeRange> {
    EpisodeRange::new(EpisodeNumber::whole(from)?, EpisodeNumber::whole(to)?)
}

impl Fx {
    fn anime(&self) -> PathBuf {
        self.dir.path().join("Anime")
    }

    fn anime_engine(&self, id: DownloadId) -> PathBuf {
        let hash = self.store.download(id).unwrap().unwrap().info_hash;
        self.anime().join(".engine").join(hash.to_string())
    }

    fn anime_library(&self) -> Vec<String> {
        Self::entries(&self.anime())
    }

    fn anime_placed(&self, id: DownloadId, index: usize) -> PathBuf {
        let file = &self.files(id)[index];
        self.anime()
            .join(&file.placed.as_ref().expect("placed").path)
    }

    /// A complete anime download in placing, its files written in its
    /// engine folder, each recorded with the role its name gives.
    fn add_anime(
        &self,
        seed: u8,
        title: Option<&str>,
        target: Option<DownloadTarget>,
        files: &[(&str, Media)],
    ) -> DownloadId {
        self.add_anime_as(seed, title, target, files, &[], DownloadPurpose::Download)
    }

    /// As [`Fx::add_anime`], with the records `records` gives by index,
    /// and the purpose; a cached one is left as added.
    fn add_anime_as(
        &self,
        seed: u8,
        title: Option<&str>,
        target: Option<DownloadTarget>,
        files: &[(&str, Media)],
        records: &[(usize, AnimeFile)],
        purpose: DownloadPurpose,
    ) -> DownloadId {
        let contents: Vec<Vec<u8>> = files
            .iter()
            .enumerate()
            .map(|(i, (_, m))| media(m, i + usize::from(seed) * 100))
            .collect();
        let size = |m: &Media, data: &[u8]| match m {
            Media::Sparse(_, len) => *len,
            _ => data.len() as u64,
        };
        let new = NewDownload {
            info_hash: InfoHash::V1([seed; 20]),
            kind: MediaKind::Anime,
            name: "Example Anime".into(),
            source: DownloadSource::Torrent(b"d4:infod4:name1:aee".to_vec()),
            feed: None,
            release_title: "Example Anime - 01-02".into(),
            target,
            work: None,
            work_title: title.map(str::to_owned),
            added_at: Timestamp::from_millis(1),
            purpose,
        };
        let list = files
            .iter()
            .zip(&contents)
            .enumerate()
            .map(|(i, ((path, m), data))| NewFile {
                index: u32::try_from(i).unwrap(),
                rel_path: PathBuf::from(path),
                size: size(m, data),
                selected: true,
                volumes: None,
                anime: Some(records.iter().find(|(at, _)| *at == i).map_or(
                    AnimeFile {
                        role: role(path),
                        companion_of: None,
                        season: None,
                        episodes: None,
                    },
                    |(_, record)| *record,
                )),
            })
            .collect();
        let id = self.store.download_add(&new, list).unwrap().id;
        if purpose == DownloadPurpose::Download {
            self.store
                .download_set_state(id, DownloadState::Placing, None, Timestamp::from_millis(2))
                .unwrap();
        }
        let folder = self.anime_engine(id);
        for ((path, m), data) in files.iter().zip(&contents) {
            let path = folder.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, data).unwrap();
            let len = size(m, data);
            if len != data.len() as u64 {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(len)
                    .unwrap();
            }
        }
        id
    }

    fn anime_folders_created(&self) -> Vec<PathBuf> {
        self.store
            .download_folders_created(MediaKind::Anime, &self.anime())
            .unwrap()
    }
}

/// One episode with two subtitles, audio and a font, another episode in
/// MP4, and two files that are neither.
fn season_two() -> [(&'static str, Media); 8] {
    [
        ("[Group] Example Anime S2 - 05 [1080p].mkv", Media::Mkv),
        (
            "[Group] Example Anime S2 - 05 [1080p].es-419.ass",
            Media::Ass,
        ),
        (
            "[Group] Example Anime S2 - 05 [1080p].Signs.en.ass",
            Media::Ass,
        ),
        ("[Group] Example Anime S2 - 05 [1080p].ja.mka", Media::Mka),
        ("Example Anime S2 - 06v2.mp4", Media::Mp4),
        ("Fonts/Example Sans.ttf", Media::Font),
        ("readme.txt", Media::Bytes(b"read me")),
        ("setup.exe", Media::Bytes(b"MZ\x90\0")),
    ]
}

const SEASON_TWO: [&str; 6] = [
    "Example Anime/Fonts/Example Sans.ttf",
    "Example Anime/Season 02/Example Anime - S02E05.Signs.en.ass",
    "Example Anime/Season 02/Example Anime - S02E05.es-419.ass",
    "Example Anime/Season 02/Example Anime - S02E05.ja.mka",
    "Example Anime/Season 02/Example Anime - S02E05.mkv",
    "Example Anime/Season 02/Example Anime - S02E06.mp4",
];

#[test]
fn episodes_and_their_companions_are_placed_scanned_and_linked() {
    let fx = Fx::new();
    let id = fx.add_anime(1, Some("Example Anime"), Some(target("77")), &season_two());
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (6, 2));
    assert_eq!(placed.link, Link::Linked);
    assert_eq!(fx.anime_library(), SEASON_TWO);
    assert_eq!(
        fx.library(),
        Vec::<String>::new(),
        "nothing in the manga folder"
    );
    let files = fx.files(id);
    for (i, f) in files.iter().enumerate().take(6) {
        let engine = fx.anime_engine(id).join(&f.rel_path);
        let library = fx.anime_placed(id, i);
        assert_eq!(fs::read(&engine).unwrap(), fs::read(&library).unwrap());
        // The whole-file hash, taken while copying.
        assert_eq!(f.placed.as_ref().unwrap().hash, hash_path(&engine).unwrap());
        let (a, b) = (
            fs::metadata(&engine).unwrap(),
            fs::metadata(&library).unwrap(),
        );
        assert_ne!((a.dev(), a.ino()), (b.dev(), b.ino()), "never shared");
    }
    for left in ["readme.txt", "setup.exe"] {
        assert!(
            fx.anime_engine(id).join(left).exists(),
            "left in the engine"
        );
    }
    assert_eq!(
        fx.anime_folders_created(),
        [
            PathBuf::from("Example Anime"),
            PathBuf::from("Example Anime/Fonts"),
            PathBuf::from("Example Anime/Season 02"),
        ]
    );
    // The scan made them an anime work of two episodes, the companions
    // paired again, and the work was linked.
    let work = placed.work.expect("a work");
    let stored = fx.store.work(work).unwrap().unwrap();
    assert_eq!(stored.kind, MediaKind::Anime);
    assert_eq!(stored.path, Path::new("Example Anime"));
    let chapters = fx.store.chapters(work).unwrap();
    let mut numbers: Vec<Option<Number>> = chapters.iter().map(|c| c.number).collect();
    numbers.sort();
    assert_eq!(
        numbers,
        [Number::whole(5), Number::whole(6)],
        "our numbers, read back"
    );
    let five = chapters
        .iter()
        .find(|c| c.number == Number::whole(5))
        .unwrap();
    assert_eq!(five.file.path, files[0].placed.as_ref().unwrap().path);
    let extras = fx.store.chapter_extras(five.id).unwrap().unwrap();
    assert_eq!(extras.season, Some(Season::new(2)));
    let mut companions: Vec<(String, Option<String>, Option<String>)> = extras
        .companions
        .iter()
        .map(|c| (file_name(&c.path), c.language.clone(), c.label.clone()))
        .collect();
    companions.sort();
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(
        companions,
        [
            (
                "Example Anime - S02E05.Signs.en.ass".into(),
                some("en"),
                some("Signs")
            ),
            (
                "Example Anime - S02E05.es-419.ass".into(),
                some("es-419"),
                None
            ),
            ("Example Anime - S02E05.ja.mka".into(), some("ja"), None),
        ]
    );
    let link = fx.store.link(work, &tracker()).unwrap().unwrap();
    assert_eq!(link.remote_id.as_str(), "77");
    assert_eq!(fx.scans.load(Ordering::SeqCst), 1);
}

#[test]
fn placing_anime_again_changes_nothing() {
    let fx = Fx::new();
    let id = fx.add_anime(2, Some("Example Anime"), None, &season_two());
    let first = fx.placement.place(id).unwrap();
    let records = fx.files(id);
    let second = fx.placement.place(id).unwrap();
    assert_eq!(second.work, first.work);
    assert_eq!((second.placed, second.unreadable), (6, 2));
    assert_eq!(fx.files(id), records);
    assert_eq!(fx.anime_library(), SEASON_TWO, "no second copy");
}

#[test]
fn files_that_are_not_videos_are_refused_whatever_their_names() {
    let fx = Fx::new();
    let id = fx.add_anime(
        3,
        Some("Example Anime"),
        None,
        &[
            // A playlist and a program named as videos.
            (
                "Example Anime - 01.mkv",
                Media::Bytes(b"#EXTM3U\nhttp://feed.example.test/x.mkv\n"),
            ),
            (
                "Example Anime - 02.mp4",
                Media::Bytes(b"\x7fELF\x02\x01\x01\0"),
            ),
            // A real container under a name the player is not given.
            ("Example Anime - 03.avi", Media::Mkv),
            // Companions and a font of no placed video.
            ("Example Anime - 01.en.ass", Media::Ass),
            ("Fonts/Example Sans.ttf", Media::Font),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (0, 5));
    assert_eq!(placed.link, Link::NoWork);
    assert_eq!(fx.anime_library(), Vec::<String>::new());
    assert!(
        fx.files(id)
            .iter()
            .all(|f| f.status == FileStatus::Unreadable && f.intent.is_none())
    );
}

#[test]
fn companions_are_placed_only_with_their_video_and_when_they_pass() {
    static ASS: Media = Media::Ass;
    static FONT: Media = Media::Font;
    let fx = Fx::new();
    let id = fx.add_anime(
        4,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime - 01.mkv", Media::Mkv),
            ("Example Anime - 02.mkv", Media::Mkv),
            // Kept: an SRT of episode 1.
            ("Example Anime - 01.fr.srt", Media::Srt),
            // No video of episode 3, and two videos to choose from.
            ("Example Anime - 03.en.ass", Media::Ass),
            // Not what their names say.
            ("Example Anime - 01.en.ass", Media::Mkv),
            ("Example Anime - 02.mka", Media::Ass),
            // Over the caps.
            (
                "Example Anime - 01.ja.ass",
                Media::Sparse(&ASS, MAX_SUBTITLE_BYTES + 1),
            ),
            ("Fonts/Big.ttf", Media::Sparse(&FONT, MAX_FONT_BYTES + 1)),
            ("Fonts/Fake.ttf", Media::Bytes(b"#!/bin/sh\nexit 0\n")),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (3, 6));
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Example Anime - E01.fr.srt",
            "Example Anime/Example Anime - E01.mkv",
            "Example Anime/Example Anime - E02.mkv",
        ]
    );
    assert!(
        !fx.anime().join("Example Anime/Fonts").exists(),
        "no folder for fonts that were all refused"
    );
}

#[test]
fn specials_ranges_and_containers_get_our_names() {
    let fx = Fx::new();
    let id = fx.add_anime(
        5,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime - OVA 01.mkv", Media::Mkv),
            ("Example Anime - 01-02.mkv", Media::Mkv),
            // The extension follows the container found, not the name.
            ("Example Anime - 03v2.m4v", Media::Mp4),
            ("Example Anime - 04.mp4", Media::Mkv),
            ("Example Anime S00E01.mkv", Media::Mkv),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!(placed.placed, 5);
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Example Anime - E01-E02.mkv",
            "Example Anime/Example Anime - E03.mp4",
            "Example Anime/Example Anime - E04.mkv",
            "Example Anime/Specials/Example Anime - OVA 01.mkv",
            "Example Anime/Specials/Example Anime - S00E01.mkv",
        ]
    );
    let work = placed.work.unwrap();
    let mut numbers: Vec<(String, Option<Number>)> = fx
        .store
        .chapters(work)
        .unwrap()
        .into_iter()
        .map(|c| (file_name(&c.file.path), c.number))
        .collect();
    numbers.sort();
    assert_eq!(
        numbers,
        [
            ("Example Anime - E01-E02.mkv".into(), Number::whole(1)),
            ("Example Anime - E03.mp4".into(), Number::whole(3)),
            ("Example Anime - E04.mkv".into(), Number::whole(4)),
            // An extra has no number, as the scanner reads one.
            ("Example Anime - OVA 01.mkv".into(), None),
            ("Example Anime - S00E01.mkv".into(), Number::whole(1)),
        ]
    );
}

#[test]
fn the_records_numbers_and_pairing_win_over_the_names() {
    let fx = Fx::new();
    let record = |role, companion_of, season: Option<u32>, episodes| AnimeFile {
        role,
        companion_of,
        season: season.map(Season::new),
        episodes,
    };
    let id = fx.add_anime_as(
        6,
        Some("Example Anime"),
        None,
        &[
            // An absolute number the match mapped to season 2.
            ("Example Anime - 27.mkv", Media::Mkv),
            ("Example Anime - 28.mkv", Media::Mkv),
            ("Subs/English.ass", Media::Ass),
            ("Example Anime - 12.5.mkv", Media::Mkv),
            // Named after its video, whose stem holds a dot.
            ("Subs/Example Anime - 12.5.en.ass", Media::Ass),
        ],
        &[
            (0, record(FileRole::Video, None, Some(2), episodes(3, 3))),
            (2, record(FileRole::Subtitle, Some(1), None, None)),
            (4, record(FileRole::Subtitle, Some(3), None, None)),
        ],
        DownloadPurpose::Download,
    );
    fx.placement.place(id).unwrap();
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Example Anime - E12.5.en.ass",
            "Example Anime/Example Anime - E12.5.mkv",
            "Example Anime/Example Anime - E28.English.ass",
            "Example Anime/Example Anime - E28.mkv",
            "Example Anime/Season 02/Example Anime - S02E03.mkv",
        ]
    );
}

#[test]
fn companions_pair_by_stem_folder_and_number_as_the_scanner_does() {
    let fx = Fx::new();
    let id = fx.add_anime(
        17,
        Some("Example Anime"),
        None,
        &[
            // Two videos of one episode: only the stem tells them apart.
            ("Example Anime - 01.mkv", Media::Mkv),
            ("Example Anime - 01v2.mkv", Media::Mkv),
            ("Example Anime - 01v2.en.ass", Media::Ass),
            ("Example Anime - 02.mkv", Media::Mkv),
            // By the episode its name gives, from another folder.
            ("Subs/Example Anime 02 [eng].ass", Media::Ass),
            // The season comes from the torrent's folder.
            ("Season 3/Example Anime - 07.mkv", Media::Mkv),
            // Artwork is never a font, whatever its bytes.
            ("poster.jpg", Media::Font),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (6, 1));
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Example Anime - E01 (2).en.ass",
            "Example Anime/Example Anime - E01 (2).mkv",
            "Example Anime/Example Anime - E01.mkv",
            "Example Anime/Example Anime - E02.eng.ass",
            "Example Anime/Example Anime - E02.mkv",
            "Example Anime/Season 03/Example Anime - S03E07.mkv",
        ]
    );
}

#[test]
fn a_font_at_the_cap_is_placed() {
    static FONT: Media = Media::Font;
    let fx = Fx::new();
    let id = fx.add_anime(
        18,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime - 01.mkv", Media::Mkv),
            (
                "Fonts/Example Sans.ttf",
                Media::Sparse(&FONT, MAX_FONT_BYTES),
            ),
        ],
    );
    assert_eq!(fx.placement.place(id).unwrap().placed, 2);
}

#[test]
fn hostile_names_never_leave_the_work_folder() {
    let fx = Fx::new();
    let id = fx.add_anime(
        7,
        Some("../../Example: Anime"),
        None,
        &[
            ("-rf - 01.mkv", Media::Mkv),
            ("-rf - 01.\u{202e}en.ass", Media::Ass),
            ("CON - 02.mkv", Media::Mkv),
            ("Ex\u{202e}vkm.exe - 03.mkv", Media::Mkv),
            ("Sub/<x>?*| - 04.mkv", Media::Mkv),
            (".hidden/..Example - 05.mkv", Media::Mkv),
            ("Fonts/..\u{2215}..\u{2215}evil.ttf", Media::Font),
        ],
    );
    let placed = fx.placement.place(id).unwrap();
    assert_eq!(placed.placed, 7);
    let library = fx.anime_library();
    assert_eq!(library.len(), 7);
    for path in &library {
        assert!(path.starts_with("Example - Anime/"), "{path}");
        assert!(
            Path::new(path).components().all(|c| match c {
                Component::Normal(n) => {
                    let n = n.to_str().unwrap();
                    !n.starts_with(['.', '-']) && !n.contains('\u{202e}')
                }
                _ => false,
            }),
            "{path}"
        );
    }
    // Nothing anywhere but the two folders and the database.
    let mut top: Vec<String> = fs::read_dir(fx.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with("library.sqlite3"))
        .collect();
    top.sort();
    assert_eq!(top, ["Anime", "Manga"]);
}

#[test]
fn links_are_never_followed_in_the_engine_or_the_library() {
    let fx = Fx::new();
    let outside = fx.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    // The user's season folder is a link to a folder elsewhere.
    let work = fx.anime().join("Example Anime");
    fs::create_dir(&work).unwrap();
    symlink(&outside, work.join("Season 02")).unwrap();
    let id = fx.add_anime(
        8,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime S2 - 01.mkv", Media::Mkv),
            ("Example Anime S2 - 02.mkv", Media::Mkv),
        ],
    );
    // A video of the engine's replaced with a link to another file of the
    // same size.
    let linked = fx.anime_engine(id).join("Example Anime S2 - 02.mkv");
    fs::remove_file(&linked).unwrap();
    fs::write(outside.join("same size.mkv"), media(&Media::Mkv, 9999)).unwrap();
    symlink(outside.join("same size.mkv"), &linked).unwrap();
    let placed = fx.placement.place(id).unwrap();
    assert_eq!((placed.placed, placed.unreadable), (1, 1));
    assert_eq!(
        fx.anime_library(),
        [
            // The user's link, as it was.
            "Example Anime/Season 02",
            "Example Anime/Season 02 (2)/Example Anime - S02E01.mkv",
        ]
    );
    let there: Vec<_> = fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(there, ["same size.mkv"], "nothing put through the link");
    // Only the folder placement made is recorded.
    assert_eq!(
        fx.anime_folders_created(),
        [PathBuf::from("Example Anime/Season 02 (2)")]
    );
}

#[test]
fn a_users_episode_is_never_overwritten_and_companions_follow_ours() {
    let fx = Fx::new();
    let users = fx
        .anime()
        .join("Example Anime/Season 02/Example Anime - S02E05.mkv");
    fs::create_dir_all(users.parent().unwrap()).unwrap();
    fs::write(&users, b"the user's own episode").unwrap();
    let id = fx.add_anime(
        9,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime S2 - 05.mkv", Media::Mkv),
            ("Example Anime S2 - 05.en.ass", Media::Ass),
        ],
    );
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(&users).unwrap(), b"the user's own episode");
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Season 02/Example Anime - S02E05 (2).en.ass",
            "Example Anime/Season 02/Example Anime - S02E05 (2).mkv",
            "Example Anime/Season 02/Example Anime - S02E05.mkv",
        ]
    );
    assert_eq!(
        fx.anime_folders_created(),
        Vec::<PathBuf>::new(),
        "the folders were the user's"
    );
}

/// A companion whose name is taken (a second English subtitle, or a
/// file of the user's) keeps its language and its video: the clash
/// suffix goes into its label, never after the language nor onto the
/// video's stem, where the scanner would read another video's.
#[test]
fn a_companions_clash_keeps_its_language_and_its_video() {
    let fx = Fx::new();
    let users = fx
        .anime()
        .join("Example Anime/Season 02/Example Anime - S02E05.ass");
    fs::create_dir_all(users.parent().unwrap()).unwrap();
    fs::write(&users, b"the user's own subtitle").unwrap();
    let subtitle = AnimeFile {
        role: FileRole::Subtitle,
        companion_of: Some(0),
        season: None,
        episodes: None,
    };
    let id = fx.add_anime_as(
        19,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime S2 - 05.mkv", Media::Mkv),
            ("Example Anime S2 - 05.en.ass", Media::Ass),
            ("Subs/Example Anime S2 - 05.en.ass", Media::Ass),
            ("Example Anime S2 - 05.ass", Media::Ass),
            ("Example Anime S2 - 05.Signs.en.ass", Media::Ass),
            ("Extra/Example Anime S2 - 05.Signs.en.ass", Media::Ass),
        ],
        &[
            (1, subtitle),
            (2, subtitle),
            (3, subtitle),
            (4, subtitle),
            (5, subtitle),
        ],
        DownloadPurpose::Download,
    );
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(&users).unwrap(), b"the user's own subtitle");
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Season 02/Example Anime - S02E05.(2).ass",
            "Example Anime/Season 02/Example Anime - S02E05.(2).en.ass",
            "Example Anime/Season 02/Example Anime - S02E05.Signs (2).en.ass",
            "Example Anime/Season 02/Example Anime - S02E05.Signs.en.ass",
            "Example Anime/Season 02/Example Anime - S02E05.ass",
            "Example Anime/Season 02/Example Anime - S02E05.en.ass",
            "Example Anime/Season 02/Example Anime - S02E05.mkv",
        ]
    );
    // The scanner reads each language back, after the video's stem.
    let video = "Example Anime - S02E05.";
    for (index, language) in [
        (1, Some("en")),
        (2, Some("en")),
        (3, None),
        (4, Some("en")),
        (5, Some("en")),
    ] {
        let placed = fx.anime_placed(id, index);
        let name = placed.file_name().unwrap().to_str().unwrap();
        let suffix = name
            .strip_prefix(video)
            .and_then(|rest| rest.strip_suffix(".ass"))
            .unwrap_or_else(|| panic!("{name} is not its video's"));
        assert_eq!(
            video::language_and_label(suffix).0.as_deref(),
            language,
            "{name}"
        );
    }
}

/// The folder of a video placed before a crash, gone or made a link by
/// the user since: its companion is left in the engine's copy, and the
/// rest of the download is still placed, rather than every later run
/// failing on that folder.
#[test]
fn a_companion_whose_videos_folder_went_is_left_and_the_rest_placed() {
    for replace in [false, true] {
        let fx = Fx::new();
        let id = fx.add_anime(
            20,
            Some("Example Anime"),
            None,
            &[
                ("Example Anime S2 - 05.mkv", Media::Mkv),
                ("Example Anime S2 - 05.en.ass", Media::Ass),
                ("Example Anime - 06.mkv", Media::Mkv),
            ],
        );
        fs::create_dir_all(fx.anime().join("Example Anime")).unwrap();
        if replace {
            let elsewhere = fx.dir.path().join("elsewhere");
            fs::create_dir_all(&elsewhere).unwrap();
            symlink(&elsewhere, fx.anime().join("Example Anime/Season 02")).unwrap();
        }
        // Placed before a crash; its folder is not there any more.
        let video = Path::new("Example Anime/Season 02/Example Anime - S02E05.mkv");
        fx.store.download_intend_placement(id, 0, video).unwrap();
        fx.store
            .download_mark_file(
                id,
                0,
                domain::download::Placement::Placed(PlacedFile {
                    path: video.to_owned(),
                    modified: Timestamp::from_millis(3),
                    hash: ContentHash::from_bytes([1; 32]),
                }),
            )
            .unwrap();
        let placed = fx.placement.place(id).unwrap();
        let files = fx.files(id);
        assert_eq!(files[1].status, FileStatus::Unreadable, "replace {replace}");
        assert_eq!(files[2].status, FileStatus::Placed, "replace {replace}");
        assert_eq!(placed.placed, 2, "replace {replace}");
        if replace {
            let elsewhere = fx.dir.path().join("elsewhere");
            assert_eq!(
                fs::read_dir(elsewhere).unwrap().count(),
                0,
                "never followed"
            );
        }
    }
}

#[test]
fn a_video_copied_before_a_crash_is_confirmed_and_its_part_goes() {
    let fx = Fx::new();
    fx.disk.clones.store(false, Ordering::SeqCst);
    let id = fx.add_anime(
        10,
        Some("Example Anime"),
        None,
        &[
            ("Example Anime S2 - 05.mkv", Media::Mkv),
            ("Example Anime S2 - 05.en.ass", Media::Ass),
        ],
    );
    let season = fx.anime().join("Example Anime/Season 02");
    fs::create_dir_all(&season).unwrap();
    let intent = Path::new("Example Anime/Season 02/Example Anime - S02E05.mkv");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    fs::copy(
        fx.anime_engine(id).join("Example Anime S2 - 05.mkv"),
        fx.anime().join(intent),
    )
    .unwrap();
    // The subtitle's copy was cut short before its rename.
    let sub = Path::new("Example Anime/Season 02/Example Anime - S02E05.en.ass");
    fx.store.download_intend_placement(id, 1, sub).unwrap();
    let part = season.join(part_name(id, 1));
    fs::write(&part, b"[Script").unwrap();
    fx.placement.place(id).unwrap();
    let files = fx.files(id);
    assert_eq!(
        files[0].placed.as_ref().unwrap().path,
        intent,
        "no second name"
    );
    assert_eq!(files[1].placed.as_ref().unwrap().path, sub);
    assert!(!part.exists());
    assert_eq!(
        fx.anime_library(),
        [
            "Example Anime/Season 02/Example Anime - S02E05.en.ass",
            "Example Anime/Season 02/Example Anime - S02E05.mkv",
        ]
    );
}

#[test]
fn an_intent_over_a_users_video_of_the_same_size_is_dropped() {
    let fx = Fx::new();
    let id = fx.add_anime(
        11,
        Some("Example Anime"),
        None,
        &[("Example Anime - 01.mkv", Media::Mkv)],
    );
    fs::create_dir(fx.anime().join("Example Anime")).unwrap();
    let intent = Path::new("Example Anime/Example Anime - E01.mkv");
    fx.store.download_intend_placement(id, 0, intent).unwrap();
    // The user put a file of theirs there in between, of the same size.
    let theirs = media(&Media::Mkv, 9999);
    let engine = fs::read(fx.anime_engine(id).join("Example Anime - 01.mkv")).unwrap();
    assert_eq!(theirs.len(), engine.len());
    fs::write(fx.anime().join(intent), &theirs).unwrap();
    fx.placement.place(id).unwrap();
    assert_eq!(fs::read(fx.anime().join(intent)).unwrap(), theirs);
    assert_eq!(
        fx.files(id)[0].placed.as_ref().unwrap().path,
        Path::new("Example Anime/Example Anime - E01 (2).mkv")
    );
}

#[test]
fn playback_moves_to_the_chapters_the_scan_made() {
    let fx = Fx::new();
    let id = fx.add_anime(
        12,
        Some("Example Anime"),
        Some(target("78")),
        &[
            ("Example Anime - 01.mkv", Media::Mkv),
            ("Example Anime - 02.mkv", Media::Mkv),
        ],
    );
    let at = Timestamp::from_millis(1_800_000_000_000);
    let record = |index, position, watched| {
        fx.store
            .download_record_playback(
                id,
                index,
                EpisodeProgress {
                    position: Some(PlaybackPosition::from_millis(position, 1_440_000).unwrap()),
                    played_ms: None,
                    watched,
                    updated_at: at,
                },
            )
            .unwrap();
    };
    record(0, 1_400_000, Some(Watched { at }));
    record(1, 600_000, None);
    let placed = fx.placement.place(id).unwrap();
    let chapters = fx.store.chapters(placed.work.unwrap()).unwrap();
    let progress = |n| {
        let chapter = chapters
            .iter()
            .find(|c| c.number == Number::whole(n))
            .unwrap();
        fx.store.episode_progress(chapter.id).unwrap().unwrap()
    };
    assert_eq!(progress(1).watched, Some(Watched { at }));
    assert_eq!(
        progress(2).position.map(PlaybackPosition::position_millis),
        Some(600_000)
    );
    assert_eq!(progress(2).watched, None);
    assert!(
        fx.files(id).iter().all(|f| f.playback.is_none()),
        "moved, not copied"
    );
}

#[test]
fn a_placed_episode_is_never_executable() {
    for clones in [true, false] {
        let fx = Fx::new();
        fx.disk.clones.store(clones, Ordering::SeqCst);
        let id = fx.add_anime(
            13,
            Some("Example Anime"),
            None,
            &[
                ("Example Anime - 01.mkv", Media::Mkv),
                ("Example Anime - 01.en.ass", Media::Ass),
            ],
        );
        for f in fx.files(id) {
            let engine = fx.anime_engine(id).join(&f.rel_path);
            fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fx.placement.place(id).unwrap();
        for i in 0..2 {
            let mode = fs::metadata(fx.anime_placed(id, i)).unwrap().mode();
            assert_eq!(mode & 0o7777, 0o644, "clones: {clones}");
        }
    }
}

#[test]
fn a_cached_episode_is_placed_only_once_kept() {
    let fx = Fx::new();
    let id = fx.add_anime_as(
        14,
        Some("Example Anime"),
        None,
        &[("Example Anime - 01.mkv", Media::Mkv)],
        &[],
        DownloadPurpose::Cache,
    );
    fx.store
        .download_set_state(id, DownloadState::Seeding, None, Timestamp::from_millis(2))
        .unwrap();
    assert!(matches!(fx.placement.place(id), Err(PlaceError::Gone)));
    assert_eq!(fx.anime_library(), Vec::<String>::new());
    // Keep: a download now, handed to placement as the service does.
    assert!(fx.store.download_promote(id).unwrap());
    fx.store
        .download_set_state(id, DownloadState::Placing, None, Timestamp::from_millis(3))
        .unwrap();
    let placed = fx.placement.place(id).unwrap();
    assert_eq!(placed.placed, 1);
    assert_eq!(
        fx.anime_library(),
        ["Example Anime/Example Anime - E01.mkv"]
    );
}

#[test]
fn removal_deletes_only_the_anime_files_still_as_placed() {
    let fx = Fx::new();
    let id = fx.add_anime(15, Some("Example Anime"), None, &season_two());
    fx.placement.place(id).unwrap();
    // The user edited one subtitle.
    let edited = fx.anime_placed(id, 1);
    fs::write(&edited, b"[Script Info]\nTitle: the user's own fix\n").unwrap();
    let download = fx.removed(id);
    assert!(fx.placement.delete(&download));
    assert_eq!(
        fx.anime_library(),
        ["Example Anime/Season 02/Example Anime - S02E05.es-419.ass"]
    );
    // The fonts folder went, empty; the season and work folders hold the
    // user's file and stay.
    assert!(!fx.anime().join("Example Anime/Fonts").exists());
    assert_eq!(
        fx.anime_folders_created(),
        [
            PathBuf::from("Example Anime"),
            PathBuf::from("Example Anime/Season 02"),
        ]
    );
}

#[test]
fn without_an_anime_folder_anime_waits() {
    let fx = Fx::new();
    let id = fx.add_anime(16, Some("Example Anime"), None, &season_two());
    let without = Placement::new(PlacementSetup {
        store: fx.store.clone(),
        downloads_folder: fx.manga(),
        engine_root: fx.manga().join(".engine"),
        anime: None,
        disk: Arc::clone(&fx.disk) as Arc<dyn Disk>,
        scanned: Arc::new(|| {}),
        repackers: Arc::new(|| None),
    });
    assert!(matches!(without.place(id), Err(PlaceError::Unsupported)));
    assert_eq!(fx.anime_library(), Vec::<String>::new());
    assert!(fx.files(id).iter().all(|f| f.status == FileStatus::Pending));
}
