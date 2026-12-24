// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime release-name parsing. Every title and group here is made up.

use std::time::{Duration, Instant};

use parser::anime::{
    AnimeRelease, AudioCodec, AudioTracks, BitDepth, Kind, MAX_GROUP, MAX_INPUT, MAX_UNKNOWN,
    MAX_UNKNOWN_LEN, Resolution, Source, Subtitles, VideoCodec, parse,
};
use parser::manga::Confidence;
use parser::matching::normalise;

/// One expected reading. Episodes are written as the numbers display.
struct Case {
    name: &'static str,
    title: Option<&'static str>,
    season: Option<(u32, u32)>,
    episodes: Option<(&'static str, &'static str)>,
    version: Option<u8>,
    kind: Kind,
    group: Option<&'static str>,
}

const fn case(name: &'static str, title: &'static str) -> Case {
    Case {
        name,
        title: Some(title),
        season: None,
        episodes: None,
        version: None,
        kind: Kind::Regular,
        group: None,
    }
}

impl Case {
    const fn season(mut self, start: u32, end: u32) -> Self {
        self.season = Some((start, end));
        self
    }
    const fn ep(mut self, start: &'static str, end: &'static str) -> Self {
        self.episodes = Some((start, end));
        self
    }
    const fn v(mut self, version: u8) -> Self {
        self.version = Some(version);
        self
    }
    const fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }
    const fn group(mut self, group: &'static str) -> Self {
        self.group = Some(group);
        self
    }
    const fn no_title(mut self) -> Self {
        self.title = None;
        self
    }
}

fn episodes(r: &AnimeRelease) -> Option<(String, String)> {
    r.episodes
        .map(|p| (p.range.start.to_string(), p.range.end.to_string()))
}

/// The names [`table`] reads, and what it expects.
const CASES: &[Case] = &[
    // The common shape, with everything.
    case(
        "[Example Subs] Example Anime S2 - 03v2 (1080p HEVC 10bit) [ABCD1234].mkv",
        "Example Anime",
    )
    .season(2, 2)
    .ep("3", "3")
    .v(2)
    .group("Example Subs"),
    case("[Group A] Example Anime - 03 [1080p]", "Example Anime")
        .ep("3", "3")
        .group("Group A"),
    case("Example Anime - 12.5", "Example Anime").ep("12.5", "12.5"),
    case("Example Anime - 1051", "Example Anime").ep("1051", "1051"),
    case("Example Anime - 03v0", "Example Anime")
        .ep("3", "3")
        .v(0),
    case("Example Anime - 03 v2", "Example Anime")
        .ep("3", "3")
        .v(2),
    case("Example Anime - 03 [v3]", "Example Anime")
        .ep("3", "3")
        .v(3),
    // Seasons.
    case("Example Anime S02 - 05", "Example Anime")
        .season(2, 2)
        .ep("5", "5"),
    case("Example Anime Season 2 - 05", "Example Anime")
        .season(2, 2)
        .ep("5", "5"),
    case("Example Anime Season2 - 05", "Example Anime")
        .season(2, 2)
        .ep("5", "5"),
    case("Example Anime Season IV - 05", "Example Anime")
        .season(4, 4)
        .ep("5", "5"),
    case("Example Anime 2nd Season - 05", "Example Anime")
        .season(2, 2)
        .ep("5", "5"),
    case("Example Anime Third Season - 05", "Example Anime")
        .season(3, 3)
        .ep("5", "5"),
    case("Example Anime S1-S3", "Example Anime").season(1, 3),
    case("Example Anime Seasons 1-3", "Example Anime").season(1, 3),
    case("Example Anime S00E01", "Example Anime")
        .season(0, 0)
        .ep("1", "1"),
    case("サンプルアニメ 第2期 第03話", "サンプルアニメ")
        .season(2, 2)
        .ep("3", "3"),
    case("サンプルアニメ 第03話", "サンプルアニメ").ep("3", "3"),
    case("サンプルアニメ 第01-12話", "サンプルアニメ").ep("1", "12"),
    // A number or numeral that ends the title stays in it.
    case("Example Anime 2 - 03", "Example Anime 2").ep("3", "3"),
    case("Example Anime II - 03", "Example Anime II").ep("3", "3"),
    // `Season V` is not read: `V` is not a numeral to the normaliser.
    case("Example Anime Season V - 03", "Example Anime Season V").ep("3", "3"),
    // Season words that are title words.
    case(
        "Example Anime Season of Lanterns - 03",
        "Example Anime Season of Lanterns",
    )
    .ep("3", "3"),
    case(
        "Example Anime Episode Zero - 03",
        "Example Anime Episode Zero",
    )
    .ep("3", "3"),
    // Episode markers.
    case(
        "Example.Anime.S02E03.1080p.WEB.x264-NOGROUP",
        "Example Anime",
    )
    .season(2, 2)
    .ep("3", "3"),
    case("Example Anime S01E01-E03", "Example Anime")
        .season(1, 1)
        .ep("1", "3"),
    case("Example Anime S01E01E02", "Example Anime")
        .season(1, 1)
        .ep("1", "2"),
    case("Example Anime S01E12.5v2", "Example Anime")
        .season(1, 1)
        .ep("12.5", "12.5")
        .v(2),
    case("Example Anime E07", "Example Anime").ep("7", "7"),
    case("Example Anime EP04", "Example Anime").ep("4", "4"),
    case("Example Anime - Ep. 4", "Example Anime").ep("4", "4"),
    case("Example Anime Episode 7", "Example Anime").ep("7", "7"),
    case("Example Anime Episodes 1-12", "Example Anime").ep("1", "12"),
    case("Example Anime #04", "Example Anime").ep("4", "4"),
    // Ranges.
    case("Example Anime - 01-12", "Example Anime").ep("1", "12"),
    case("Example Anime - 01~12", "Example Anime").ep("1", "12"),
    case("Example Anime - 01 ~ 12", "Example Anime").ep("1", "12"),
    case("Example Anime (01-24) [BD 1080p]", "Example Anime").ep("1", "24"),
    case("Example Anime [03][1080p]", "Example Anime").ep("3", "3"),
    // A spaced dash is a separator, not a range.
    case("Example Anime - 01 - 12", "Example Anime").ep("1", "1"),
    // A reversed range is not a range.
    case("Example Anime - 12-01", "Example Anime - 12-01"),
    // Bare numbers.
    case("Example Anime 03 [1080p]", "Example Anime").ep("3", "3"),
    case("Example Anime 2 03 [1080p]", "Example Anime 2").ep("3", "3"),
    // A year is not an episode, in brackets or out.
    case("Example Anime (2024) - 03", "Example Anime").ep("3", "3"),
    case("Example Anime 2024 [1080p]", "Example Anime 2024"),
    case("Example Anime (2024)", "Example Anime"),
    // Kinds.
    case("Example Anime OVA - 02", "Example Anime")
        .ep("2", "2")
        .kind(Kind::Ova),
    case("Example Anime OVA2", "Example Anime")
        .ep("2", "2")
        .kind(Kind::Ova),
    case("Example Anime OAD 1", "Example Anime")
        .ep("1", "1")
        .kind(Kind::Oad),
    case("Example Anime ONA - 04", "Example Anime")
        .ep("4", "4")
        .kind(Kind::Ona),
    case("Example Anime - SP1", "Example Anime")
        .ep("1", "1")
        .kind(Kind::Special),
    case("Example Anime Specials", "Example Anime").kind(Kind::Special),
    case("Example Anime - NCOP1", "Example Anime")
        .ep("1", "1")
        .kind(Kind::CreditlessOpening),
    case("Example Anime - NCED", "Example Anime").kind(Kind::CreditlessEnding),
    case("Example Anime - Creditless Ending 2", "Example Anime")
        .ep("2", "2")
        .kind(Kind::CreditlessEnding),
    case("Example Anime - Clean Opening", "Example Anime").kind(Kind::CreditlessOpening),
    case("Example Anime - 03 (Recap)", "Example Anime")
        .ep("3", "3")
        .kind(Kind::Recap),
    case("Example Anime - 03 - Preview", "Example Anime")
        .ep("3", "3")
        .kind(Kind::Preview),
    case("Example Anime PV", "Example Anime").kind(Kind::Preview),
    case("Example Anime the Movie [1080p]", "Example Anime").kind(Kind::Movie),
    case("Example Anime: The Movie (2024)", "Example Anime").kind(Kind::Movie),
    case("Example Anime Movie 2: The Return", "Example Anime")
        .ep("2", "2")
        .kind(Kind::Movie),
    // Kind words inside a title are the title's.
    case("The Movie Club - 03", "The Movie Club").ep("3", "3"),
    case("Special Example - 03", "Special Example").ep("3", "3"),
    case("[Group A] OVA - 02", "OVA")
        .ep("2", "2")
        .group("Group A"),
    // Groups and odd brackets.
    case("[ABCD1234] Example Anime - 03", "Example Anime")
        .ep("3", "3")
        .group("ABCD1234"),
    case("[1080p] Example Anime - 03", "Example Anime").ep("3", "3"),
    case("[Group A][Example] Anime - 03", "Anime")
        .ep("3", "3")
        .group("Group A"),
    case("【Group A】Example Anime - 03【1080p】", "Example Anime")
        .ep("3", "3")
        .group("Group A"),
    case("(Group A) Example Anime - 03", "Example Anime")
        .ep("3", "3")
        .group("Group A"),
    // An unbalanced bracket: read as plain text, no group.
    case("[Group A Example Anime - 03", "[Group A Example Anime").ep("3", "3"),
    // Separators.
    case("Example_Anime_-_03_[1080p]", "Example Anime").ep("3", "3"),
    case("Example.Anime.-.03.mkv", "Example Anime").ep("3", "3"),
    case("Example.Anime.12.5.mkv", "Example Anime").ep("12.5", "12.5"),
    case(
        "Example Anime: Second Light - 03",
        "Example Anime: Second Light",
    )
    .ep("3", "3"),
    // Ranges written with the marker on both ends.
    case("Example Anime S01E01-S01E12", "Example Anime")
        .season(1, 1)
        .ep("1", "12"),
    case("Example Anime EP01-EP12", "Example Anime").ep("1", "12"),
    // Across seasons is not one range: nothing is read.
    case("Example Anime S01E01-S02E12", "Example Anime S01E01-S02E12"),
    // A kind with a spaced range keeps the range.
    case("Example Anime - OVA 01-03", "Example Anime")
        .ep("1", "3")
        .kind(Kind::Ova),
    // A version with no episode is not part of the title.
    case("[Group A] Example Anime v2 [1080p]", "Example Anime")
        .v(2)
        .group("Group A"),
    case("Example Anime v2 - 03", "Example Anime")
        .ep("3", "3")
        .v(2),
    case("v2", "v2"),
    // Degenerate names.
    case("", "").no_title(),
    case("   ", "").no_title(),
    case("[[[[", "").no_title(),
    case("- - - 03", "").no_title().ep("3", "3"),
    case("03", "").no_title().ep("3", "3"),
];

#[test]
fn table() {
    let mut failures = Vec::new();
    for c in CASES {
        let r = parse(c.name);
        let want_eps = c.episodes.map(|(a, b)| (a.to_owned(), b.to_owned()));
        let got = (
            r.title.as_deref(),
            r.season.map(|s| (s.start, s.end)),
            episodes(&r),
            r.version,
            r.kind,
            r.group.as_deref(),
        );
        let want = (c.title, c.season, want_eps, c.version, c.kind, c.group);
        if got != want {
            failures.push(format!("{:?}\n   got {got:?}\n  want {want:?}", c.name));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn confidence() {
    let of = |name: &str| parse(name).episodes.map(|p| p.confidence);
    assert_eq!(of("Example Anime S01E02"), Some(Confidence::High));
    assert_eq!(of("Example Anime E02"), Some(Confidence::High));
    assert_eq!(of("Example Anime E2"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime Episode 2"), Some(Confidence::High));
    assert_eq!(of("Example Anime - 02"), Some(Confidence::High));
    assert_eq!(of("Example Anime - 2"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime #2"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime SP2"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime (01-12)"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime 02"), Some(Confidence::Medium));
    assert_eq!(of("Example Anime 2 02"), Some(Confidence::Low));
    assert_eq!(of("サンプルアニメ 第2話"), Some(Confidence::High));

    let season = |name: &str| parse(name).season.map(|s| s.confidence);
    assert_eq!(season("Example Anime S2"), Some(Confidence::High));
    assert_eq!(season("Example Anime Season 2"), Some(Confidence::High));
    assert_eq!(season("Example Anime Season II"), Some(Confidence::Medium));
    assert_eq!(season("サンプルアニメ 2期"), Some(Confidence::Medium));
    assert_eq!(season("サンプルアニメ 第2期"), Some(Confidence::High));
}

#[test]
fn parts() {
    for name in [
        "Example Anime Part 2 - 15",
        "Example Anime Cour 2 - 15",
        "Example Anime 2nd Part - 15",
        "Example Anime Part II - 15",
    ] {
        let r = parse(name);
        assert_eq!(r.part, Some(2), "{name}");
        assert_eq!(r.title.as_deref(), Some("Example Anime"), "{name}");
        assert_eq!(episodes(&r), Some(("15".into(), "15".into())), "{name}");
    }
    let r = parse("Example Anime S2 Part 2 - 03");
    assert_eq!((r.season.map(|s| s.start), r.part), (Some(2), Some(2)));
    assert_eq!(parse("Example Anime: Part of Us - 03").part, None);
}

#[test]
fn absolute_means_no_season() {
    assert!(parse("Example Anime - 27").is_absolute());
    assert!(!parse("Example Anime S2 - 03").is_absolute());
    assert!(!parse("Example Anime S2").is_absolute());
    assert!(!parse("Example Anime").is_absolute());
}

#[test]
fn batch_and_complete() {
    let r = parse("[Group A] Example Anime - 01-12 [1080p] [Batch]");
    assert!(r.batch && !r.complete);
    let r = parse("[Group A] Example Anime Complete Batch [1080p]");
    assert!(r.batch && r.complete);
    assert_eq!(r.title.as_deref(), Some("Example Anime"));
    let r = parse("Example Anime S1-S3 Complete");
    assert!(r.complete);
    // A title word, not a marker.
    let r = parse("The Complete Lantern - 03");
    assert!(!r.complete);
    assert_eq!(r.title.as_deref(), Some("The Complete Lantern"));
}

#[test]
fn tags() {
    let r = parse(
        "[Group A] Example Anime - 03 (BD 1920x1080 x265 10-bit FLAC Opus) [Dual-Audio] \
         [Multi-Subs] [Softsubs] [Eng]",
    );
    let t = &r.tags;
    assert_eq!(t.resolution, Some(Resolution::P1080));
    assert_eq!(t.video, Some(VideoCodec::H265));
    assert_eq!(t.bit_depth, Some(BitDepth::Ten));
    assert_eq!(t.audio, vec![AudioCodec::Flac, AudioCodec::Opus]);
    assert_eq!(t.audio_tracks, Some(AudioTracks::Dual));
    assert_eq!(t.subtitles, vec![Subtitles::Multi, Subtitles::Soft]);
    assert_eq!(t.source, Some(Source::Bd));
    assert_eq!(t.unknown, vec!["Eng".to_owned()]);

    let t = parse("Example.Anime.S01E02.2160p.WEB-DL.DDP5.1.H.264-NOGROUP").tags;
    assert_eq!(t.resolution, Some(Resolution::P2160));
    assert_eq!(t.source, Some(Source::Web));
    assert_eq!(t.audio, vec![AudioCodec::Eac3]);
    assert_eq!(t.video, Some(VideoCodec::H264));

    let t = parse("Example Anime E07 [WEB 720p AAC 2.0 AVC] [RAW]").tags;
    assert_eq!(t.resolution, Some(Resolution::P720));
    assert_eq!(t.audio, vec![AudioCodec::Aac]);
    assert_eq!(t.video, Some(VideoCodec::H264));
    assert_eq!(t.subtitles, vec![Subtitles::Raw]);
    assert!(t.unknown.is_empty(), "{:?}", t.unknown);

    let t = parse("Example Anime Hi10P - 03 [HDTV 4K TrueHD AC3]").tags;
    assert_eq!(t.bit_depth, Some(BitDepth::Ten));
    assert_eq!(t.video, Some(VideoCodec::H264));
    assert_eq!(t.source, Some(Source::Tv));
    assert_eq!(t.resolution, Some(Resolution::P2160));
    assert_eq!(t.audio, vec![AudioCodec::Ac3, AudioCodec::TrueHd]);

    let t = parse("Example Anime - 03 [DVDRip 576p XviD MP3] [Multi Audio] [Hardsub]").tags;
    assert_eq!(t.source, Some(Source::Dvd));
    assert_eq!(t.resolution, Some(Resolution::P576));
    assert_eq!(t.video, Some(VideoCodec::Mpeg4));
    assert_eq!(t.audio, vec![AudioCodec::Mp3]);
    assert_eq!(t.audio_tracks, Some(AudioTracks::Multi));
    assert_eq!(t.subtitles, vec![Subtitles::Hard]);

    let t = parse("Example Anime - 03 [900p AV1 12bit]").tags;
    assert_eq!(t.resolution, Some(Resolution::Other(900)));
    assert_eq!(t.video, Some(VideoCodec::Av1));
    assert_eq!(t.bit_depth, Some(BitDepth::Twelve));
}

#[test]
fn tag_words_in_a_title_stay_there() {
    // Words a title may hold: neither cut nor tagged before the number.
    for (name, title) in [
        ("Example Opus - 03 [1080p]", "Example Opus"),
        ("Example Web Anime - 03", "Example Web Anime"),
        ("The Raw Lantern - 03", "The Raw Lantern"),
        ("Example Dual - 03", "Example Dual"),
    ] {
        let r = parse(name);
        assert_eq!(r.title.as_deref(), Some(title), "{name}");
        assert!(r.tags.audio.is_empty() && r.tags.source.is_none(), "{name}");
        assert!(r.tags.subtitles.is_empty() && r.tags.audio_tracks.is_none());
    }
    // Technical tags end the title even with no number after them.
    let r = parse("Example Anime 1080p WEB");
    assert_eq!(r.title.as_deref(), Some("Example Anime"));
    assert_eq!(r.tags.source, Some(Source::Web));
    // And tags right before the number come out of the title.
    let r = parse("Example Anime BD - 03");
    assert_eq!(r.title.as_deref(), Some("Example Anime"));
    assert_eq!(r.tags.source, Some(Source::Bd));
    let r = parse("[Group A] Example Anime Dual Audio [1080p]");
    assert_eq!(r.title.as_deref(), Some("Example Anime"));
    assert_eq!(r.tags.audio_tracks, Some(AudioTracks::Dual));
}

#[test]
fn crc32_is_kept_as_data() {
    let r = parse("[Group A] Example Anime - 03 (1280x720 AVC AAC)[ABCDEF01].mkv");
    assert_eq!(r.crc32, Some(0xABCD_EF01));
    assert_eq!(r.tags.resolution, Some(Resolution::P720));
    assert_eq!(
        parse("Example Anime - 03 [abcdef01]").crc32,
        Some(0xABCD_EF01)
    );
    // The last one wins; the other is an unknown word.
    let r = parse("Example Anime - 03 [ABCD1234] [EFAB5678]");
    assert_eq!(r.crc32, Some(0xEFAB_5678));
    assert_eq!(r.tags.unknown, vec!["ABCD1234".to_owned()]);
    // Not eight hex digits.
    assert_eq!(parse("Example Anime - 03 [ABCD123]").crc32, None);
    assert_eq!(parse("Example Anime - 03 [ABCD12345]").crc32, None);
    assert_eq!(parse("Example Anime - 03 [ABCDEFGH]").crc32, None);
    // A leading bracket is the group, even when it looks like a CRC.
    let r = parse("[ABCD1234] Example Anime - 03");
    assert_eq!((r.crc32, r.group.as_deref()), (None, Some("ABCD1234")));
}

#[test]
fn group_is_opaque_and_bounded() {
    let long = "G".repeat(MAX_GROUP + 1);
    let r = parse(&format!("[{long}] Example Anime - 03"));
    assert_eq!(r.group, None);
    let r = parse(&format!("[{}] Example Anime - 03", "G".repeat(MAX_GROUP)));
    assert_eq!(r.group.map(|g| g.len()), Some(MAX_GROUP));
    // A trailing bracket is never the group.
    let r = parse("Example Anime - 03 [Group A]");
    assert_eq!(r.group, None);
    assert_eq!(r.tags.unknown, vec!["Group".to_owned(), "A".to_owned()]);
    // Hidden characters are dropped from the group.
    let r = parse("[Group\u{200b} A\u{202e}] Example Anime - 03");
    assert_eq!(r.group.as_deref(), Some("Group A"));
}

#[test]
fn unknown_words_are_bounded() {
    let words: Vec<String> = (0..40).map(|i| format!("Word{i}x")).collect();
    let r = parse(&format!("Example Anime - 03 [{}]", words.join(" ")));
    assert_eq!(r.tags.unknown.len(), MAX_UNKNOWN);
    let long = "w".repeat(MAX_UNKNOWN_LEN + 1);
    let r = parse(&format!("Example Anime - 03 [{long} Short Short short]"));
    assert_eq!(r.tags.unknown, vec!["Short".to_owned()]);
}

/// Boundaries a mutation pass of `parser::anime` left open.
#[test]
fn boundaries() {
    let eps = |name: &str| episodes(&parse(name));
    let one = |n: &str| Some((n.to_owned(), n.to_owned()));
    // A CRC32 is eight hex digits, not nine with a leading zero.
    assert_eq!(parse("Example Anime - 03 [0ABCD1234]").crc32, None);
    // One dot is not a dotted name.
    assert_eq!(
        parse("Example.Anime").title.as_deref(),
        Some("Example.Anime")
    );
    // An extension alone is not dropped.
    assert_eq!(parse(".mkv").title.as_deref(), Some("mkv"));
    // Dots in brackets stay: only the text outside is dotted.
    assert_eq!(
        parse("Example.Anime.03.[Some.Word]").tags.unknown,
        vec!["Some.Word".to_owned()]
    );
    // A glued marker with a dot.
    assert_eq!(eps("Example Anime Ep.4"), one("4"));
    // A separator comes before a kind's own number.
    assert_eq!(eps("Example Anime OVA 2 - 03"), one("3"));
    // A bracket number of five digits, or a decimal beside other words,
    // is not an episode.
    assert_eq!(eps("Example Anime [12345]"), None);
    assert_eq!(eps("Example Anime [1080p 2.0]"), None);
    // `#` is trimmed from the title's end.
    assert_eq!(
        parse("Example Anime # 03").title.as_deref(),
        Some("Example Anime")
    );
    // The first part counts.
    assert_eq!(parse("Example Anime Part 2 - 03 (Part 3)").part, Some(2));
    // Each audio codec once.
    assert_eq!(
        parse("Example Anime - 03 [AAC AAC]").tags.audio,
        vec![AudioCodec::Aac]
    );
    // `Hi10` without the P.
    let t = parse("Example Anime - 03 [Hi10]").tags;
    assert_eq!(
        (t.bit_depth, t.video),
        (Some(BitDepth::Ten), Some(VideoCodec::H264))
    );
    // A wave dash is a separator.
    assert_eq!(
        parse("Example Anime \u{301c} 03")
            .episodes
            .map(|p| p.confidence),
        Some(Confidence::High)
    );
    // A full episode word glued to an unpadded number is sure.
    assert_eq!(
        parse("Example Anime Episode5")
            .episodes
            .map(|p| p.confidence),
        Some(Confidence::High)
    );
    // An unknown word of exactly the longest length is kept.
    let word = "w".repeat(MAX_UNKNOWN_LEN);
    assert_eq!(
        parse(&format!("Example Anime - 03 [{word}]")).tags.unknown,
        vec![word]
    );
    // A season outside brackets wins over one inside.
    assert_eq!(
        parse("Example Anime [S1 Box] Season 2")
            .season
            .map(|s| s.start),
        Some(2)
    );
}

#[test]
fn input_is_cut() {
    let padding = "x".repeat(MAX_INPUT);
    assert_eq!(parse(&format!("{padding} - 03")).episodes, None);
    let mut name = "a".repeat(MAX_INPUT - 1);
    name.push('é');
    assert!(parse(&name).title.is_some_and(|t| t.len() < MAX_INPUT));
}

#[test]
fn long_hostile_names_parse_quickly() {
    let shapes = [
        "1.".repeat(MAX_INPUT),
        "- ".repeat(MAX_INPUT),
        "S1E".repeat(MAX_INPUT),
        "[(".repeat(MAX_INPUT),
        "[a]".repeat(MAX_INPUT),
        "第".repeat(MAX_INPUT),
        "話".repeat(MAX_INPUT),
        "1話".repeat(MAX_INPUT),
        "Season ".repeat(MAX_INPUT),
        "dual ".repeat(MAX_INPUT),
        "0".repeat(MAX_INPUT),
        "01-".repeat(MAX_INPUT),
        "v1 ".repeat(MAX_INPUT),
        ".".repeat(MAX_INPUT),
        "\u{202e}".repeat(MAX_INPUT),
        format!("[{}]", "ABCD1234 ".repeat(MAX_INPUT)),
    ];
    let start = Instant::now();
    let rounds = 20;
    for _ in 0..rounds {
        for shape in &shapes {
            let _ = parse(shape);
        }
    }
    let per_name = start.elapsed() / (rounds * u32::try_from(shapes.len()).unwrap());
    // Generous for a debug build on a loaded machine.
    assert!(
        per_name < Duration::from_millis(20),
        "{per_name:?} per name"
    );
}

/// The titles of a sample of release names normalise to what the
/// matcher would compare, the season and kind words taken out.
#[test]
fn titles_normalise_like_tracker_titles() {
    for (name, normal) in [
        ("[Group A] Example Anime S2 - 03", "example anime"),
        ("Example Anime 2 - 03", "example anime 2"),
        ("Example Anime II - 03", "example anime 2"),
        ("Example Anime OVA - 02", "example anime"),
        ("Example.Anime.S01E02.1080p", "example anime"),
    ] {
        assert_eq!(
            parse(name).title.map(|t| normalise(&t)).as_deref(),
            Some(normal),
            "{name}"
        );
    }
}

/// Inputs proptest found where the matcher's normal form of a title
/// changed on a second pass.
#[test]
fn normal_form_is_a_fixed_point() {
    for name in [
        // Capital sharp s.
        "\u{1e9e}-\"",
        // Marks on either side of a dropped apostrophe.
        "\u{1ee42}\u{1e01b}'\u{c55}",
        // Final sigma that stops being final.
        "\u{ab30}.\u{1d6ba}\u{cbc}\u{a0}",
    ] {
        let title = parse(name).title.unwrap();
        let once = normalise(&title);
        assert_eq!(normalise(&once), once, "{name:?}");
    }
}

/// 500 release names parsed, and their titles normalised. The budget is
/// for a release build: `cargo nextest run --release -p parser
/// --run-ignored only anime_timing`. Ignored by default, because a debug
/// build on a loaded machine is not a stable measure. Scoring against a
/// work's titles comes with anime matching (M3 plan, PR 8).
#[test]
#[ignore = "timing; run in a release build"]
fn anime_timing() {
    let names: Vec<String> = (0..500)
        .map(|i| {
            let title = ["Example Anime", "Example Anime Gaiden", "Another Story"][i % 3];
            match i % 4 {
                0 => format!(
                    "[Group {}] {title} S{} - {:02}v2 (1080p HEVC 10bit AAC) [ABCD{:04X}].mkv",
                    i % 7,
                    i % 3 + 1,
                    i % 24 + 1,
                    i
                ),
                1 => format!(
                    "{}.S01E{:02}.1080p.WEB-DL.DDP5.1.H.264-NOGROUP",
                    title.replace(' ', "."),
                    i % 24
                ),
                2 => format!(
                    "[Group {}] {title} (01-{:02}) [BD 1080p FLAC] [Dual Audio]",
                    i % 5,
                    i % 24 + 2
                ),
                _ => format!("[Group {}] {title} OVA - {:02} [720p]", i % 5, i % 6),
            }
        })
        .collect();
    let start = Instant::now();
    let titles: Vec<Option<String>> = names
        .iter()
        .map(|name| parse(name).title.map(|t| normalise(&t)))
        .collect();
    let elapsed = start.elapsed();
    println!("500 anime releases: {elapsed:?}");
    assert!(titles.iter().all(Option::is_some));
    if !cfg!(debug_assertions) {
        assert!(elapsed < Duration::from_millis(10), "took {elapsed:?}");
    }
}

mod properties {
    use super::*;
    use parser::manga::Number;
    use proptest::prelude::*;

    /// Title words with no digits that no table knows: no kind, tag,
    /// marker, ordinal or roman word.
    fn title() -> impl Strategy<Value = String> {
        prop::collection::vec("[A-Z][a-z]{3,8}", 1..4)
            .prop_map(|w| w.join(" "))
            .prop_filter("no keywords", |t| {
                t.split(' ').all(|w| {
                    let w = w.to_lowercase();
                    let reserved = [
                        "special",
                        "specials",
                        "movie",
                        "movies",
                        "film",
                        "recap",
                        "recaps",
                        "preview",
                        "previews",
                        "trailer",
                        "teaser",
                        "yokoku",
                        "batch",
                        "complete",
                        "season",
                        "seasons",
                        "part",
                        "cour",
                        "episode",
                        "episodes",
                        "dual",
                        "multi",
                        "opus",
                        "vorbis",
                        "raws",
                        "subs",
                        "subbed",
                        "first",
                        "second",
                        "third",
                        "fourth",
                        "fifth",
                        "sixth",
                        "seventh",
                        "eighth",
                        "ninth",
                        "tenth",
                        "hdtv",
                        "tvrip",
                        "webrip",
                        "bdrip",
                        "bluray",
                        "dvdrip",
                        "hevc",
                        "bdmv",
                        "bdremux",
                        "dualaudio",
                        "dvdremux",
                        "hardsub",
                        "hardsubs",
                        "hdtvrip",
                        "multisub",
                        "multisubs",
                        "softsub",
                        "softsubs",
                        "subtitled",
                        "webdl",
                        "flac",
                        "lpcm",
                        "truehd",
                        "xvid",
                        "divx",
                        "mpeg",
                        "gekijouban",
                        "ovas",
                        "oads",
                        "onas",
                        "creditless",
                        "textless",
                        "clean",
                        "the",
                    ];
                    !reserved.contains(&w.as_str())
                        && !w.starts_with("sp")
                        && !w.starts_with("ep")
                        && !w.starts_with("ova")
                        && !w.starts_with("oad")
                        && !w.starts_with("ona")
                        && !w.starts_with("oav")
                        && !w.starts_with("pv")
                        && !w.starts_with("nc")
                        && !w.starts_with("movie")
                        && !w.starts_with("film")
                        && !w.starts_with("recap")
                        && !w.starts_with("preview")
                        && !w.starts_with("trailer")
                        && !w.starts_with("teaser")
                        && !w.starts_with("special")
                })
            })
    }

    fn number() -> impl Strategy<Value = Number> {
        (0u32..100_000, prop_oneof![Just(0u16), 1u16..1000])
            .prop_map(|(whole, thousandths)| Number { whole, thousandths })
    }

    fn visible(text: &str) -> bool {
        !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
        })
    }

    fn check_invariants(r: &AnimeRelease) -> Result<(), TestCaseError> {
        if let Some(p) = r.episodes {
            prop_assert!(p.range.start <= p.range.end);
        }
        if let Some(s) = r.season {
            prop_assert!(s.start <= s.end);
        }
        prop_assert!(r.tags.audio.windows(2).all(|w| w[0] < w[1]));
        prop_assert!(r.tags.subtitles.windows(2).all(|w| w[0] < w[1]));
        prop_assert!(r.tags.unknown.len() <= MAX_UNKNOWN);
        for word in &r.tags.unknown {
            prop_assert!(!word.is_empty() && word.chars().count() <= MAX_UNKNOWN_LEN);
            prop_assert!(visible(word));
        }
        if let Some(group) = &r.group {
            prop_assert!(!group.is_empty() && group.chars().count() <= MAX_GROUP);
            prop_assert!(visible(group));
        }
        if let Some(title) = &r.title {
            prop_assert!(visible(title));
            prop_assert!(title.chars().any(char::is_alphanumeric));
            prop_assert_eq!(title.trim(), title.as_str());
            prop_assert!(!title.contains("  "));
            // The matcher's normal form is a fixed point, within its input
            // cap (`&` reads as `and`, so it can outgrow it).
            let once = normalise(title);
            if once.len() <= MAX_INPUT {
                prop_assert_eq!(normalise(&once), once);
            }
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn never_panics(name in "\\PC{0,1500}") {
            let r = parse(&name);
            check_invariants(&r)?;
            // Deterministic.
            prop_assert_eq!(parse(&name), r);
        }

        #[test]
        fn any_chars_never_panic(name in any::<String>()) {
            check_invariants(&parse(&name))?;
        }

        /// Names made of the characters the parser branches on.
        #[test]
        fn soup_never_panics(
            name in "[\\[\\](){}【】 .\\-~_#vVsSeEpP0-9a-fA-F第話期x+]{0,200}",
        ) {
            check_invariants(&parse(&name))?;
        }

        /// What is past the cap changes nothing.
        #[test]
        fn the_cap_is_a_cut(name in "\\PC{0,1200}", tail in "\\PC{0,64}") {
            let cut = {
                let mut end = name.len().min(MAX_INPUT);
                while !name.is_char_boundary(end) {
                    end -= 1;
                }
                &name[..end]
            };
            if name.len() >= MAX_INPUT {
                prop_assert_eq!(parse(&format!("{name}{tail}")), parse(cut));
            }
        }

        /// Episode numbers come back as written.
        #[test]
        fn numbers_round_trip(start in number(), len in 0u32..50, padded in any::<bool>()) {
            let end = Number { whole: start.whole + len, ..start };
            let text = |n: Number| if padded && n.whole < 10 {
                format!("0{n}")
            } else {
                n.to_string()
            };
            let written = if len == 0 {
                text(start)
            } else {
                format!("{}-{}", text(start), text(end))
            };
            for name in [
                format!("Example Anime - {written} [1080p]"),
                format!("Example Anime S01E{written}"),
                format!("Example Anime Episode {written}"),
            ] {
                let r = parse(&name);
                let range = r.episodes.map(|p| p.range);
                prop_assert_eq!(range.map(|r| r.start), Some(start), "{}", name);
                prop_assert_eq!(range.map(|r| r.end), Some(end), "{}", name);
            }
        }

        /// A name built from parts parses back into those parts.
        #[test]
        fn release_round_trip(
            group in "Group [A-Z]{1,3}",
            title in title(),
            season in prop::option::of(1u32..30),
            season_form in 0usize..3,
            first in 1u32..500,
            len in 0u32..30,
            version in prop::option::of(2u8..9),
            crc in any::<u32>(),
            kind in prop_oneof![Just(None), Just(Some(("OVA", Kind::Ova))), Just(Some(("Movie", Kind::Movie)))],
        ) {
            let season_text = season.map_or_default(|s| match season_form {
                0 => format!(" S{s}"),
                1 => format!(" Season {s}"),
                _ => format!(" {s}{} Season", match s % 10 {
                    1 if s != 11 => "st",
                    2 if s != 12 => "nd",
                    3 if s != 13 => "rd",
                    _ => "th",
                }),
            });
            let kind_text = kind.map_or_default(|(w, _)| format!(" {w}"));
            let last = first + len;
            let episodes = if len == 0 { format!("{first:02}") } else { format!("{first:02}-{last:02}") };
            let version_text = version.map_or_default(|v| format!("v{v}"));
            let name = format!(
                "[{group}] {title}{season_text}{kind_text} - {episodes}{version_text} (1080p x264 AAC) [{crc:08X}].mkv"
            );
            let r = parse(&name);
            prop_assert_eq!(r.group.as_deref(), Some(group.as_str()), "{}", name);
            prop_assert_eq!(r.title.as_deref(), Some(title.as_str()), "{}", name);
            prop_assert_eq!(r.season.map(|s| s.start), season, "{}", name);
            let range = r.episodes.map(|p| (p.range.start, p.range.end));
            prop_assert_eq!(range, Some((Number::whole(first), Number::whole(last))), "{}", name);
            prop_assert_eq!(r.version, version);
            prop_assert_eq!(r.crc32, Some(crc));
            prop_assert_eq!(r.kind, kind.map_or(Kind::Regular, |(_, k)| k));
            prop_assert_eq!(r.tags.resolution, Some(Resolution::P1080));
            prop_assert_eq!(r.tags.video, Some(VideoCodec::H264));
            prop_assert_eq!(&r.tags.audio, &vec![AudioCodec::Aac]);
            prop_assert!(r.tags.unknown.is_empty());
            // The parsed title alone reads back as the same title.
            prop_assert_eq!(parse(&title).title, Some(title));
        }

        #[test]
        fn one_name_parses_within_budget(name in "\\PC{0,1024}") {
            let start = Instant::now();
            let _ = parse(&name);
            // Generous for a debug build; the average is far lower.
            prop_assert!(start.elapsed() < Duration::from_millis(20));
        }
    }
}

#[test]
fn disc_volumes_are_not_episodes() {
    for (name, volumes) in [
        ("[Example Subs] Example Show - Volume 1-3 (BD 720p)", (1, 3)),
        ("[Example Subs] Example Show Vol.2 [BD 1080p]", (2, 2)),
        ("[Example Subs] Example Show Vol. 1 - 4 (BD 1080p)", (1, 4)),
        ("[Example Subs] Example Show Vols 4-6 (DVD)", (4, 6)),
        ("[Example Subs] Example Show [Volume 5] (BD)", (5, 5)),
    ] {
        let r = parse(name);
        assert_eq!(r.title.as_deref(), Some("Example Show"), "{name}");
        assert_eq!(r.volumes, Some(volumes), "{name}");
        assert_eq!(r.episodes, None, "{name}");
    }
    // A volume beside an episode number leaves the episode alone.
    let r = parse("[Example Subs] Example Show Vol.2 - 05 [1080p]");
    assert_eq!(r.volumes, Some((2, 2)));
    assert_eq!(
        r.episodes.map(|p| p.range.start),
        Some(parser::manga::Number::whole(5))
    );
    // `Volume` with no number, or a word that only starts like it, is
    // part of the title.
    let r = parse("[Example Subs] Example Volume Club - 03 [1080p]");
    assert_eq!(r.title.as_deref(), Some("Example Volume Club"));
    assert_eq!(r.volumes, None);
    let r = parse("[Example Subs] Voltage Example - 03 [1080p]");
    assert_eq!(r.title.as_deref(), Some("Voltage Example"));
    assert_eq!(r.volumes, None);
}
