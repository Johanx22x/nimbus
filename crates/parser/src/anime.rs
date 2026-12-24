// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Anime release names, as feed items carry them (M3 plan, scope 3).
//!
//! [`parse`] reads a name such as `[Example Subs] Example Anime S2 - 03v2
//! (1080p HEVC 10bit) [ABCD1234].mkv` into an [`AnimeRelease`]: the title,
//! the season and part, the episode number or range, the version, the
//! kind, batch and complete markers, the tags, the group and the CRC32.
//! Everything is data: nothing here decides what to download, and the
//! group is opaque text that is never compared with a list in code.
//!
//! # How a name is read
//!
//! - A known video or `.torrent` extension is dropped, then hidden
//!   characters ([`domain::text`]) and full-width forms are cleaned as in
//!   [`crate::release`]. A name with no spaces and at least two dots
//!   (`Example.Anime.S01E02.1080p`) has its dots read as spaces, except
//!   in decimals such as `12.5` or `2.0`.
//! - The group is the first bracket, when nothing comes before it and it
//!   is not only tag words or numbers; a bracket at the end is never the
//!   group. The CRC32 is the last other bracket that holds exactly eight
//!   hex digits.
//! - The title ends at the first season, part or episode marker, at the
//!   episode number, or at a technical tag such as `1080p`, `x264` or
//!   `BD`. Kind, batch, complete and version words and technical tags
//!   that end the title (`Example Anime OVA - 02`, `Example Anime v2
//!   [1080p]`) are taken out of it, as long as
//!   some title is left. Other kind words, and tag words that are also
//!   ordinary words (`Web`, `TV`, `Opus`, `Raw`, `Dual`), are part of the
//!   title before its end (`The Movie Club - 03` is a regular episode)
//!   and count only after it or in brackets.
//! - The episode is, in order: an `S01E02` pair, an episode marker
//!   (`E02`, `Ep 2`, `Episode 2`, `#2`, `第2話`), a number after a ` - `
//!   separator, a kind with its number (`SP1`, `OVA 2`, `NCOP1`), a
//!   bracket that holds a number or range (`(01-12)`), or else the last
//!   bare number. Text outside brackets is tried before text inside.
//!   Four-digit years (1900 to 2099) are never bare episodes.
//! - A disc volume (`Vol. 2`, `Volume 1-3`) ends the title like a
//!   marker, and its numbers are never episodes: a volume holds an
//!   unknown run of them.
//! - A season comes from `S2`, `Season 2`, `Season II`, `2nd Season`,
//!   `Second Season` or `第2期`. Roman numerals follow
//!   [`crate::matching::normalise`]: `II` to `IX`, never `I`, `V` or `X`,
//!   and only after `Season` or `Part`. A number or numeral that only
//!   ends the title stays in the title: `Example Anime 2 - 03` is the
//!   work `Example Anime 2`, episode 3, with no season, since the
//!   normaliser reads it as the same tokens as a tracker title `Example
//!   Anime 2` or `Example Anime II`.
//!
//! Input is cut to [`MAX_INPUT`] bytes and every step is linear in it.

use crate::manga::{Confidence, Number, NumberRange, Parsed};
use crate::release::{self, Span};

pub use crate::release::{MAX_GROUP, MAX_INPUT};

/// Most unknown bracket words kept in [`Tags::unknown`].
pub const MAX_UNKNOWN: usize = 16;

/// Longest unknown word kept, in characters; longer ones are dropped.
pub const MAX_UNKNOWN_LEN: usize = 32;

/// File extensions dropped before parsing, in lowercase.
const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "webm", "avi", "mov", "wmv", "flv", "ogm", "ts", "m2ts", "torrent",
];

/// What a release holds, beyond its numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    /// A regular episode or batch of them.
    #[default]
    Regular,
    /// A special (`SP`, `Special`).
    Special,
    /// An original video animation (`OVA`, `OAV`).
    Ova,
    /// An original animation DVD (`OAD`).
    Oad,
    /// An original net animation (`ONA`).
    Ona,
    /// A film (`Movie`, `Film`, `Gekijouban`).
    Movie,
    /// A recap episode.
    Recap,
    /// An opening without credits (`NCOP`, `Creditless OP`).
    CreditlessOpening,
    /// An ending without credits (`NCED`, `Creditless ED`).
    CreditlessEnding,
    /// A preview, trailer or teaser (`PV`).
    Preview,
}

/// A season number or range, such as `S2` or `S01-S03`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Season {
    /// The first season.
    pub start: u32,
    /// The last season; equal to `start` for one season.
    pub end: u32,
    /// How sure the parser is.
    pub confidence: Confidence,
}

impl Season {
    /// Whether more than one season is covered.
    #[must_use]
    pub fn is_range(&self) -> bool {
        self.start != self.end
    }
}

/// The vertical resolution a name gives (`1080p`, `1920x1080`, `4K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resolution {
    /// 480 lines.
    P480,
    /// 576 lines.
    P576,
    /// 720 lines.
    P720,
    /// 1080 lines.
    P1080,
    /// 1440 lines.
    P1440,
    /// 2160 lines (`4K`).
    P2160,
    /// Any other height from 144 to 4320 lines.
    Other(u16),
}

impl Resolution {
    /// The resolution of `height` lines, or None outside 144 to 4320.
    #[must_use]
    pub fn from_height(height: u16) -> Option<Self> {
        Some(match height {
            480 => Self::P480,
            576 => Self::P576,
            720 => Self::P720,
            1080 => Self::P1080,
            1440 => Self::P1440,
            2160 => Self::P2160,
            144..=4320 => Self::Other(height),
            _ => return None,
        })
    }

    /// The height in lines.
    #[must_use]
    pub fn height(self) -> u16 {
        match self {
            Self::P480 => 480,
            Self::P576 => 576,
            Self::P720 => 720,
            Self::P1080 => 1080,
            Self::P1440 => 1440,
            Self::P2160 => 2160,
            Self::Other(h) => h,
        }
    }
}

/// A video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VideoCodec {
    /// H.264 / AVC (`x264`, `AVC`, `Hi10P`).
    H264,
    /// H.265 / HEVC (`x265`, `HEVC`).
    H265,
    /// AV1.
    Av1,
    /// VP9.
    Vp9,
    /// MPEG-2.
    Mpeg2,
    /// MPEG-4 Part 2 (`XviD`, `DivX`).
    Mpeg4,
}

/// Bits per colour sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BitDepth {
    /// 8 bits.
    Eight,
    /// 10 bits (`10bit`, `Hi10P`).
    Ten,
    /// 12 bits.
    Twelve,
}

/// An audio codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioCodec {
    /// AAC.
    Aac,
    /// AC-3 (`AC3`, `DD`).
    Ac3,
    /// E-AC-3 (`EAC3`, `DDP`, `DD+`).
    Eac3,
    /// FLAC.
    Flac,
    /// Opus.
    Opus,
    /// Vorbis.
    Vorbis,
    /// DTS, any variant.
    Dts,
    /// `TrueHD`.
    TrueHd,
    /// MP3.
    Mp3,
    /// PCM (`PCM`, `LPCM`).
    Pcm,
}

/// More than one audio language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioTracks {
    /// Two languages (`Dual Audio`).
    Dual,
    /// More than two (`Multi Audio`, `Multi`).
    Multi,
}

/// A subtitle marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subtitles {
    /// Subtitled, no more said (`Sub`, `Subs`, `Subbed`).
    Subbed,
    /// Several subtitle languages (`Multi-Subs`).
    Multi,
    /// Subtitles as a separate track (`Softsub`).
    Soft,
    /// Subtitles burnt into the picture (`Hardsub`).
    Hard,
    /// No subtitles (`RAW`).
    Raw,
}

/// Where the video comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// A broadcast (`TV`, `HDTV`, `TVRip`).
    Tv,
    /// A web stream (`WEB`, `WEB-DL`, `WEBRip`).
    Web,
    /// A Blu-ray disc (`BD`, `BDRip`, `BluRay`, `BDRemux`).
    Bd,
    /// A DVD (`DVD`, `DVDRip`).
    Dvd,
}

/// The tags of a release name. Each field holds the first value found,
/// or for lists every value once, sorted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tags {
    /// The resolution.
    pub resolution: Option<Resolution>,
    /// The video codec.
    pub video: Option<VideoCodec>,
    /// The bit depth.
    pub bit_depth: Option<BitDepth>,
    /// The audio codecs, sorted, each once.
    pub audio: Vec<AudioCodec>,
    /// Dual or multi audio.
    pub audio_tracks: Option<AudioTracks>,
    /// The subtitle markers, sorted, each once.
    pub subtitles: Vec<Subtitles>,
    /// The video source.
    pub source: Option<Source>,
    /// Words in brackets (other than the group's) that the parser does
    /// not know, as written, in order, each once ignoring case: at most
    /// [`MAX_UNKNOWN`], each at most [`MAX_UNKNOWN_LEN`] characters.
    pub unknown: Vec<String>,
}

/// What an anime release name says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnimeRelease {
    /// The title: the text before the first marker or number, without
    /// brackets, separators or the kind and tag words that end it.
    pub title: Option<String>,
    /// The season or season range.
    pub season: Option<Season>,
    /// The part or cour (`Part 2`, `Cour 2`).
    pub part: Option<u32>,
    /// The episode number or range. For a kind with its own numbering
    /// (`SP1`, `NCOP2`), the number within that kind.
    pub episodes: Option<Parsed>,
    /// The release version (`v2`), when one is given.
    pub version: Option<u8>,
    /// What the release holds.
    pub kind: Kind,
    /// A `Batch` marker.
    pub batch: bool,
    /// A `Complete` marker.
    pub complete: bool,
    /// The disc volumes (`Vol. 2`, `Volume 1-3`): first and last. A
    /// volume holds an unknown run of episodes, so its numbers are never
    /// read as episodes.
    pub volumes: Option<(u32, u32)>,
    /// The tags.
    pub tags: Tags,
    /// The bracketed text taken for the releasing group, cleaned. Opaque:
    /// shown as plain text, never matched in code.
    pub group: Option<String>,
    /// The CRC32 a bracket gives (`[ABCD1234]`), as data: nothing checks
    /// it here.
    pub crc32: Option<u32>,
}

impl AnimeRelease {
    /// Whether the episode numbers count from the first episode of the
    /// series rather than of a season: the name has episodes and no
    /// season. That covers both a first season and absolute numbering
    /// of a later one (`Example Anime - 27`); telling them apart takes
    /// the tracker's episode counts, which this parser does not have.
    #[must_use]
    pub fn is_absolute(&self) -> bool {
        self.season.is_none() && self.episodes.is_some()
    }
}

/// Parses one anime release name.
///
/// ```
/// use parser::anime::{parse, BitDepth, Kind, Resolution, VideoCodec};
/// let r = parse("[Example Subs] Example Anime S2 - 03v2 (1080p HEVC 10bit) [ABCD1234].mkv");
/// assert_eq!(r.title.as_deref(), Some("Example Anime"));
/// assert_eq!(r.group.as_deref(), Some("Example Subs"));
/// assert_eq!(r.season.map(|s| s.start), Some(2));
/// assert_eq!(r.episodes.unwrap().range.start.to_string(), "3");
/// assert_eq!(r.version, Some(2));
/// assert_eq!(r.kind, Kind::Regular);
/// assert_eq!(r.tags.resolution, Some(Resolution::P1080));
/// assert_eq!(r.tags.video, Some(VideoCodec::H265));
/// assert_eq!(r.tags.bit_depth, Some(BitDepth::Ten));
/// assert_eq!(r.crc32, Some(0xABCD_1234));
/// ```
#[must_use]
pub fn parse(name: &str) -> AnimeRelease {
    let mut chars: Vec<char> = release::sanitise(strip_extension(release::cut(name, MAX_INPUT)))
        .into_iter()
        .map(|c| match c {
            '–' | '—' | '〜' => '-',
            c => c,
        })
        .collect();
    let spans = release::brackets(&chars);

    let group_span = leading_group(&chars, &spans);
    let group = group_span.and_then(|s| release::clean(&chars[s.inner()]));
    let crc_span = spans
        .iter()
        .rev()
        .copied()
        .filter(|s| Some(*s) != group_span)
        .find(|s| crc_of(&chars[s.inner()]).is_some());
    let crc32 = crc_span.and_then(|s| crc_of(&chars[s.inner()]));
    for span in [group_span, crc_span].into_iter().flatten() {
        chars[span.open..=span.close].fill(' ');
    }

    let mut bracket_of: Vec<Option<usize>> = vec![None; chars.len()];
    for (k, span) in spans.iter().enumerate() {
        if Some(*span) != group_span && Some(*span) != crc_span {
            bracket_of[span.open..=span.close].fill(Some(k));
        }
    }
    if is_dotted(&chars, &bracket_of) {
        for i in 0..chars.len() {
            if chars[i] == '.' && bracket_of[i].is_none() && !keeps_dot(&chars, i) {
                chars[i] = ' ';
            }
        }
    }

    let tokens = tokenise(&chars, &bracket_of);
    let items = scan(&tokens);
    assemble(&chars, &bracket_of, &tokens, &items, group, crc32)
}

/// `name` without a trailing video or `.torrent` extension.
fn strip_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty() && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) =>
        {
            stem
        }
        _ => name,
    }
}

/// The first bracket, when only whitespace comes before it, it fits
/// [`MAX_GROUP`], and it holds a word the parser does not know.
fn leading_group(chars: &[char], spans: &[Span]) -> Option<Span> {
    let span = *spans.first()?;
    let inner = &chars[span.inner()];
    let generic = |text: &str| {
        let no_brackets = vec![None; text.chars().count()];
        let chars: Vec<char> = text.chars().collect();
        let tokens = tokenise(&chars, &no_brackets);
        scan(&tokens)
            .iter()
            .all(|item| !matches!(item.what, What::Word))
    };
    (chars[..span.open].iter().all(|c| c.is_whitespace()) && inner.len() <= MAX_GROUP)
        .then(|| release::clean(inner))
        .flatten()
        .filter(|text| !generic(text))
        .map(|_| span)
}

/// The CRC32 a bracket holds: exactly eight hex digits, spaces aside.
fn crc_of(inner: &[char]) -> Option<u32> {
    let text: String = inner.iter().filter(|c| !c.is_whitespace()).collect();
    (text.len() == 8 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(&text, 16).ok())
        .flatten()
}

/// Whether the text outside brackets uses dots for spaces: no space
/// between its first and last visible characters, and two dots or more.
fn is_dotted(chars: &[char], bracket_of: &[Option<usize>]) -> bool {
    let outside: Vec<char> = chars
        .iter()
        .zip(bracket_of)
        .filter(|(_, b)| b.is_none())
        .map(|(c, _)| *c)
        .collect();
    let text: String = outside.into_iter().collect();
    let text = text.trim();
    !text.contains(char::is_whitespace) && text.matches('.').count() >= 2
}

/// Whether a dot in a dotted name is a decimal point: a digit before it,
/// one or two digits after, then the end, a dot, a dash or a bracket.
fn keeps_dot(chars: &[char], i: usize) -> bool {
    if !(i > 0 && chars[i - 1].is_ascii_digit()) {
        return false;
    }
    let digits = chars[i + 1..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    (1..=2).contains(&digits)
        && chars
            .get(i + 1 + digits)
            .is_none_or(|c| matches!(c, '.' | '-' | ' ') || closing_or_opening(*c))
}

fn closing_or_opening(c: char) -> bool {
    matches!(
        c,
        '[' | ']' | '(' | ')' | '{' | '}' | '【' | '】' | '「' | '」'
    )
}

/// A run of characters between separators.
#[derive(Debug)]
struct Token {
    /// As written.
    text: String,
    /// Lowercase, without trailing `.`, `,` or `:`.
    key: String,
    /// `key` without `-`, `.` and `_`, for word tables.
    norm: String,
    /// Index of its first char in the name.
    start: usize,
    /// The bracket it is in, if any.
    bracket: Option<usize>,
}

impl Token {
    fn has_alnum(&self) -> bool {
        self.key.chars().any(char::is_alphanumeric)
    }
}

fn tokenise(chars: &[char], bracket_of: &[Option<usize>]) -> Vec<Token> {
    let separator = |i: usize| {
        let c = chars[i];
        c.is_whitespace()
            || closing_or_opening(c)
            || matches!(c, ',' | ';' | '|')
            || (bracket_of[i].is_some() && c == '/')
    };
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if separator(i) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !separator(i) && bracket_of[i] == bracket_of[start] {
            i += 1;
        }
        let text: String = chars[start..i].iter().collect();
        let key = text
            .to_lowercase()
            .trim_end_matches(['.', ',', ':'])
            .to_owned();
        let norm = key
            .chars()
            .filter(|c| !matches!(c, '-' | '.' | '_'))
            .collect();
        tokens.push(Token {
            text,
            key,
            norm,
            start,
            bracket: bracket_of[start],
        });
    }
    tokens
}

/// A number token: a number or range, perhaps with a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Spec {
    range: NumberRange,
    version: Option<u8>,
    /// Zero-padded (`03`) or at least two digits.
    padded: bool,
    /// Digits in the whole part of the start.
    digits: usize,
    /// Whether the start has a fractional part.
    decimal: bool,
}

impl Spec {
    fn is_year(&self) -> bool {
        self.digits == 4 && !self.decimal && (1900..=2099).contains(&self.range.start.whole)
    }
}

/// What one or two tokens are.
#[derive(Debug, Clone, Copy)]
enum What {
    /// `-` or `~` between words.
    Sep,
    Season(Season),
    SeasonEpisode(Season, Spec),
    /// From an episode marker, with its confidence.
    Episode(Spec, Confidence),
    Number(Spec),
    Part(u32),
    /// A disc volume or range of them: `Vol. 2`, `Volume 1-3`.
    Volume(u32, u32),
    KindNumber(Kind, Spec),
    Kind(Kind),
    Batch,
    Complete,
    /// A tag, and whether it is technical: a word no title would hold,
    /// which ends the title.
    Tag(Hit, Option<Hit>, bool),
    /// An audio channel layout such as `5.1` after a codec.
    Channels,
    Version(u8),
    /// The article before a kind word, as in `The Movie`.
    The,
    Word,
    Punct,
}

#[derive(Debug, Clone, Copy)]
struct Item {
    what: What,
    start: usize,
    bracket: Option<usize>,
    /// Its first token.
    first: usize,
}

/// One tag value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Resolution(Resolution),
    Video(VideoCodec),
    Bits(BitDepth),
    Audio(AudioCodec),
    Tracks(AudioTracks),
    Subs(Subtitles),
    Source(Source),
}

/// Tag words that are also ordinary words a title may hold: they count
/// only after the title, and never end it.
const TITLE_WORDS: &[&str] = &[
    "opus", "vorbis", "raw", "raws", "tv", "web", "dual", "multi", "sub", "subs", "subbed", "dd",
];

const VIDEO_WORDS: &[(&str, VideoCodec)] = &[
    ("h264", VideoCodec::H264),
    ("x264", VideoCodec::H264),
    ("avc", VideoCodec::H264),
    ("avc1", VideoCodec::H264),
    ("h265", VideoCodec::H265),
    ("x265", VideoCodec::H265),
    ("hevc", VideoCodec::H265),
    ("av1", VideoCodec::Av1),
    ("vp9", VideoCodec::Vp9),
    ("mpeg2", VideoCodec::Mpeg2),
    ("xvid", VideoCodec::Mpeg4),
    ("divx", VideoCodec::Mpeg4),
];

const AUDIO_WORDS: &[(&str, AudioCodec)] = &[
    ("aac", AudioCodec::Aac),
    ("ac3", AudioCodec::Ac3),
    ("dd", AudioCodec::Ac3),
    ("eac3", AudioCodec::Eac3),
    ("ddp", AudioCodec::Eac3),
    ("dd+", AudioCodec::Eac3),
    ("flac", AudioCodec::Flac),
    ("opus", AudioCodec::Opus),
    ("vorbis", AudioCodec::Vorbis),
    ("dts", AudioCodec::Dts),
    ("dtshd", AudioCodec::Dts),
    ("dtshdma", AudioCodec::Dts),
    ("truehd", AudioCodec::TrueHd),
    ("mp3", AudioCodec::Mp3),
    ("pcm", AudioCodec::Pcm),
    ("lpcm", AudioCodec::Pcm),
];

const OTHER_TAG_WORDS: &[(&str, Hit)] = &[
    ("8bit", Hit::Bits(BitDepth::Eight)),
    ("8bits", Hit::Bits(BitDepth::Eight)),
    ("10bit", Hit::Bits(BitDepth::Ten)),
    ("10bits", Hit::Bits(BitDepth::Ten)),
    ("12bit", Hit::Bits(BitDepth::Twelve)),
    ("12bits", Hit::Bits(BitDepth::Twelve)),
    ("dualaudio", Hit::Tracks(AudioTracks::Dual)),
    ("dual", Hit::Tracks(AudioTracks::Dual)),
    ("multiaudio", Hit::Tracks(AudioTracks::Multi)),
    ("multi", Hit::Tracks(AudioTracks::Multi)),
    ("sub", Hit::Subs(Subtitles::Subbed)),
    ("subs", Hit::Subs(Subtitles::Subbed)),
    ("subbed", Hit::Subs(Subtitles::Subbed)),
    ("subtitled", Hit::Subs(Subtitles::Subbed)),
    ("multisub", Hit::Subs(Subtitles::Multi)),
    ("multisubs", Hit::Subs(Subtitles::Multi)),
    ("softsub", Hit::Subs(Subtitles::Soft)),
    ("softsubs", Hit::Subs(Subtitles::Soft)),
    ("softsubbed", Hit::Subs(Subtitles::Soft)),
    ("hardsub", Hit::Subs(Subtitles::Hard)),
    ("hardsubs", Hit::Subs(Subtitles::Hard)),
    ("hardsubbed", Hit::Subs(Subtitles::Hard)),
    ("raw", Hit::Subs(Subtitles::Raw)),
    ("raws", Hit::Subs(Subtitles::Raw)),
    ("tv", Hit::Source(Source::Tv)),
    ("hdtv", Hit::Source(Source::Tv)),
    ("tvrip", Hit::Source(Source::Tv)),
    ("hdtvrip", Hit::Source(Source::Tv)),
    ("web", Hit::Source(Source::Web)),
    ("webdl", Hit::Source(Source::Web)),
    ("webrip", Hit::Source(Source::Web)),
    ("bd", Hit::Source(Source::Bd)),
    ("bdrip", Hit::Source(Source::Bd)),
    ("bluray", Hit::Source(Source::Bd)),
    ("bdremux", Hit::Source(Source::Bd)),
    ("bdmv", Hit::Source(Source::Bd)),
    ("dvd", Hit::Source(Source::Dvd)),
    ("dvdrip", Hit::Source(Source::Dvd)),
    ("dvdremux", Hit::Source(Source::Dvd)),
];

/// Kind words; the ones marked `true` may carry a number (`SP1`, `OVA 2`).
/// Longest first where one is a prefix of another.
const KIND_WORDS: &[(&str, Kind, bool)] = &[
    ("creditlessopening", Kind::CreditlessOpening, true),
    ("creditlessending", Kind::CreditlessEnding, true),
    ("creditlessop", Kind::CreditlessOpening, true),
    ("creditlessed", Kind::CreditlessEnding, true),
    ("textlessopening", Kind::CreditlessOpening, true),
    ("textlessending", Kind::CreditlessEnding, true),
    ("textlessop", Kind::CreditlessOpening, true),
    ("textlessed", Kind::CreditlessEnding, true),
    ("cleanopening", Kind::CreditlessOpening, true),
    ("cleanending", Kind::CreditlessEnding, true),
    ("ncop", Kind::CreditlessOpening, true),
    ("nced", Kind::CreditlessEnding, true),
    ("specials", Kind::Special, false),
    ("special", Kind::Special, true),
    ("sp", Kind::Special, true),
    ("ovas", Kind::Ova, false),
    ("ova", Kind::Ova, true),
    ("oav", Kind::Ova, true),
    ("oads", Kind::Oad, false),
    ("oad", Kind::Oad, true),
    ("onas", Kind::Ona, false),
    ("ona", Kind::Ona, true),
    ("movies", Kind::Movie, false),
    ("movie", Kind::Movie, true),
    ("film", Kind::Movie, true),
    ("gekijouban", Kind::Movie, false),
    ("recaps", Kind::Recap, false),
    ("recap", Kind::Recap, true),
    ("previews", Kind::Preview, false),
    ("preview", Kind::Preview, true),
    ("pv", Kind::Preview, true),
    ("trailer", Kind::Preview, true),
    ("teaser", Kind::Preview, true),
    ("yokoku", Kind::Preview, false),
];

const ORDINAL_WORDS: &[&str] = &[
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
];

/// The tag values of one normalised word.
fn tag_of(norm: &str) -> Option<(Hit, Option<Hit>)> {
    if let Some(r) = resolution_of(norm) {
        return Some((Hit::Resolution(r), None));
    }
    if matches!(norm, "hi10p" | "hi10") {
        return Some((Hit::Bits(BitDepth::Ten), Some(Hit::Video(VideoCodec::H264))));
    }
    let lookup = |word: &str| {
        VIDEO_WORDS
            .iter()
            .find(|(w, _)| *w == word)
            .map(|(_, v)| Hit::Video(*v))
            .or_else(|| {
                AUDIO_WORDS
                    .iter()
                    .find(|(w, _)| *w == word)
                    .map(|(_, a)| Hit::Audio(*a))
            })
            .or_else(|| {
                OTHER_TAG_WORDS
                    .iter()
                    .find(|(w, _)| *w == word)
                    .map(|(_, h)| *h)
            })
    };
    if let Some(hit) = lookup(norm) {
        return Some((hit, None));
    }
    // An audio codec with its channels glued on: `AAC2.0`, `DDP5.1`.
    let codec = norm.trim_end_matches(|c: char| c.is_ascii_digit());
    if codec.len() < norm.len()
        && let Some((_, a)) = AUDIO_WORDS.iter().find(|(w, _)| *w == codec)
    {
        return Some((Hit::Audio(*a), None));
    }
    None
}

/// `1080p`, `1080i`, `1920x1080` or `4k`.
fn resolution_of(norm: &str) -> Option<Resolution> {
    if norm == "4k" {
        return Some(Resolution::P2160);
    }
    let height = if let Some((w, h)) = norm.split_once('x') {
        (digits_only(w, 3..=4) && digits_only(h, 3..=4)).then_some(h)?
    } else {
        let h = norm.strip_suffix(['p', 'i'])?;
        digits_only(h, 3..=4).then_some(h)?
    };
    Resolution::from_height(height.parse().ok()?)
}

fn digits_only(s: &str, len: std::ops::RangeInclusive<usize>) -> bool {
    len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// A kind word, and the number glued to it or given by `rest`.
fn kind_of(norm: &str) -> Option<(Kind, Option<Spec>)> {
    KIND_WORDS.iter().find_map(|(word, kind, numbered)| {
        let rest = norm.strip_prefix(word)?;
        if rest.is_empty() {
            return Some((*kind, None));
        }
        let spec = numbered.then(|| spec(rest, false)).flatten()?;
        (spec.digits <= 3).then_some((*kind, Some(spec)))
    })
}

/// A decimal number at the start of `s`: up to nine digits, then
/// optionally `.` and one to three digits. Returns it, its whole digit
/// count, and the rest.
fn number(s: &str) -> Option<(Number, usize, bool, &str)> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    let whole: u32 = s[..digits].parse().ok()?;
    let mut rest = &s[digits..];
    let mut thousandths = 0u16;
    let mut decimal = false;
    if let Some(after) = rest.strip_prefix('.') {
        let frac = after.bytes().take_while(u8::is_ascii_digit).count();
        if (1..=3).contains(&frac) {
            let padded = format!("{:0<3}", &after[..frac]);
            thousandths = padded.parse().ok()?;
            rest = &after[frac..];
            decimal = true;
        }
    }
    Some((Number { whole, thousandths }, digits, decimal, rest))
}

/// `v` and one or two digits at the start of `s`, and the rest.
fn version_prefix(s: &str) -> Option<(u8, &str)> {
    let after = s.strip_prefix('v')?;
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=2).contains(&digits) {
        return None;
    }
    Some((after[..digits].parse().ok()?, &after[digits..]))
}

/// A whole token read as an episode number or range: `03`, `12.5`,
/// `03v2`, `01-12`, `01~12`, and with `episode_marker`, `01-e12`,
/// `01-ep12` and `01e02`.
fn spec(s: &str, episode_marker: bool) -> Option<Spec> {
    let (start, digits, decimal, mut rest) = number(s)?;
    let mut version = None;
    if let Some((v, r)) = version_prefix(rest) {
        version = Some(v);
        rest = r;
    }
    let mut end = start;
    if !rest.is_empty() {
        let joined = rest
            .strip_prefix(['-', '~'])
            .map(|r| {
                if episode_marker {
                    r.strip_prefix("ep")
                        .or_else(|| r.strip_prefix('e'))
                        .unwrap_or(r)
                } else {
                    r
                }
            })
            .or_else(|| episode_marker.then(|| rest.strip_prefix('e')).flatten())?;
        let (last, _, _, mut r) = number(joined)?;
        if let Some((v, after)) = version_prefix(r) {
            version = Some(v);
            r = after;
        }
        if !r.is_empty() || last < start {
            return None;
        }
        end = last;
    }
    Some(Spec {
        range: NumberRange { start, end },
        version,
        padded: digits >= 2,
        digits,
        decimal,
    })
}

/// `s2`, `s02`, `s01-s03`, `s01-03`.
fn season_token(s: &str) -> Option<Season> {
    let rest = s.strip_prefix('s')?;
    season_range(rest).map(|(start, end)| Season {
        start,
        end,
        confidence: Confidence::High,
    })
}

/// `2`, `02`, `1-3`, `1-s3` as a season range of whole numbers of up to
/// three digits.
fn season_range(s: &str) -> Option<(u32, u32)> {
    let whole = |s: &str| {
        digits_only(s, 1..=3)
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    match s.split_once(['-', '~']) {
        None => whole(s).map(|n| (n, n)),
        Some((a, b)) => {
            let (a, b) = (whole(a)?, whole(b.strip_prefix('s').unwrap_or(b))?);
            (b >= a).then_some((a, b))
        }
    }
}

/// `II` to `IX`, as [`crate::matching::normalise`] reads them.
fn roman(s: &str) -> Option<u32> {
    Some(match s {
        "ii" => 2,
        "iii" => 3,
        "iv" => 4,
        "vi" => 6,
        "vii" => 7,
        "viii" => 8,
        "ix" => 9,
        _ => return None,
    })
}

/// `2nd`, `3rd`, `second`.
fn ordinal(s: &str) -> Option<u32> {
    if let Some(i) = ORDINAL_WORDS.iter().position(|w| *w == s) {
        return u32::try_from(i + 1).ok();
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let suffix = &s[digits..];
    ((1..=2).contains(&digits) && matches!(suffix, "st" | "nd" | "rd" | "th"))
        .then(|| s[..digits].parse().ok())
        .flatten()
}

/// A number or allowed roman numeral after `Season` or `Part`, with the
/// confidence it gives.
fn after_word(key: &str) -> Option<((u32, u32), Confidence)> {
    if let Some(range) = season_range(key) {
        return Some((range, Confidence::High));
    }
    roman(key).map(|n| ((n, n), Confidence::Medium))
}

/// `第2話`, `2話`, `第01-12話` (episodes) or `第2期` (a season) in a token:
/// where it starts in the token, in chars, and what it is.
fn japanese(text: &str) -> Option<(usize, What)> {
    if !text.contains(['話', '期']) {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let at = chars.iter().position(|c| matches!(c, '話' | '期'))?;
    let mut from = at;
    while from > 0
        && (chars[from - 1].is_ascii_digit() || matches!(chars[from - 1], '.' | '-' | '~'))
    {
        from -= 1;
    }
    let body: String = chars[from..at].iter().collect();
    let prefixed = from > 0 && chars[from - 1] == '第';
    let start = if prefixed { from - 1 } else { from };
    let what = if chars[at] == '話' {
        What::Episode(spec(&body, false)?, Confidence::High)
    } else {
        let (start, end) = season_range(&body)?;
        What::Season(Season {
            start,
            end,
            confidence: if prefixed {
                Confidence::High
            } else {
                Confidence::Medium
            },
        })
    };
    Some((start, what))
}

/// Reads the tokens into items, left to right. Two-token forms
/// (`Season 2`, `Dual Audio`, `OVA 2`) only join tokens in the same
/// bracket, or both outside.
fn scan(tokens: &[Token]) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        let next = tokens
            .get(i + 1)
            .filter(|n| n.bracket == t.bracket && n.has_alnum());
        let after_audio = items.last().is_some_and(|item: &Item| {
            item.bracket == t.bracket && matches!(item.what, What::Tag(Hit::Audio(_), ..))
        });
        let (what, start, len) = classify(t, next, after_audio);
        items.push(Item {
            what,
            start,
            bracket: t.bracket,
            first: i,
        });
        i += len;
    }
    // `Vol. 1 - 3`: a spaced range of volumes, whose end is no episode.
    // A padded or two-digit number after it is an episode: `Vol.2 - 05`.
    for k in 0..items.len().saturating_sub(2) {
        if let What::Volume(a, a2) = items[k].what
            && a == a2
            && matches!(items[k + 1].what, What::Sep)
            && let What::Number(end) = items[k + 2].what
            && items[k + 1].bracket == items[k].bracket
            && items[k + 2].bracket == items[k].bracket
            && !end.range.is_range()
            && !end.decimal
            && !end.padded
            && end.range.start.thousandths == 0
            && end.range.start.whole > a
        {
            items[k].what = What::Volume(a, end.range.start.whole);
            items[k + 1].what = What::Punct;
            items[k + 2].what = What::Punct;
        }
    }
    // `The` before a kind word.
    for k in 1..items.len() {
        if matches!(items[k].what, What::Kind(_))
            && matches!(items[k - 1].what, What::Word)
            && tokens[items[k - 1].first].key == "the"
        {
            items[k - 1].what = What::The;
        }
    }
    items
}

/// Classifies `t` (and perhaps `next`): what it is, where it starts,
/// and how many tokens it used.
fn classify(t: &Token, next: Option<&Token>, after_audio: bool) -> (What, usize, usize) {
    let push = |what: What, start: usize, len: usize| (what, start, len);
    let key = t.key.as_str();
    if let Some((offset, what)) = japanese(&t.text) {
        return push(what, t.start + offset, 1);
    }
    if matches!(key, "-" | "~") {
        return push(What::Sep, t.start, 1);
    }
    if let Some(what) = season_episode(key) {
        return push(what, t.start, 1);
    }
    if let Some(season) = season_token(key) {
        return push(What::Season(season), t.start, 1);
    }
    // `Season 2`, `Season2`, `Seasons 1-3`.
    for word in ["seasons", "season"] {
        if let Some(rest) = key.strip_prefix(word) {
            let (glued, used) = if rest.is_empty() {
                (next.map(|n| n.key.as_str()), 2)
            } else {
                (Some(rest), 1)
            };
            if let Some(((start, end), confidence)) = glued.and_then(after_word) {
                let season = Season {
                    start,
                    end,
                    confidence,
                };
                return push(What::Season(season), t.start, used);
            }
        }
    }
    // `2nd Season`, `Second Season`, `2nd Part`.
    if let (Some(n), Some(next)) = (ordinal(key), next) {
        match next.key.as_str() {
            "season" => {
                let season = Season {
                    start: n,
                    end: n,
                    confidence: Confidence::High,
                };
                return push(What::Season(season), t.start, 2);
            }
            "part" | "cour" => return push(What::Part(n), t.start, 2),
            _ => {}
        }
    }
    for word in ["part", "cour"] {
        if let Some(rest) = key.strip_prefix(word) {
            let (glued, used) = if rest.is_empty() {
                (next.map(|n| n.key.as_str()), 2)
            } else {
                (Some(rest), 1)
            };
            if let Some(((n, m), _)) = glued.and_then(after_word)
                && n == m
            {
                return push(What::Part(n), t.start, used);
            }
        }
    }
    if let Some((what, used)) = volume_marker(key, next) {
        return push(what, t.start, used);
    }
    if let Some((what, used)) = episode_marker(key, next) {
        return push(what, t.start, used);
    }
    if let Some((v, "")) = version_prefix(key) {
        return push(What::Version(v), t.start, 1);
    }
    if let Some(what) = next.and_then(|next| two_word(t, next)) {
        return push(what, t.start, 2);
    }
    if let Some(what) = word_of(&t.norm) {
        return push(what, t.start, 1);
    }
    // `x264-Group`: a tag before a dash.
    if let Some((head, _)) = t.key.split_once('-')
        && let Some(What::Tag(hit, more, technical)) = word_of(&head.replace(['.', '_'], ""))
    {
        return push(What::Tag(hit, more, technical), t.start, 1);
    }
    if let Some(spec) = spec(key, false) {
        if after_audio && spec.decimal && spec.digits == 1 {
            return push(What::Channels, t.start, 1);
        }
        return push(What::Number(spec), t.start, 1);
    }
    let what = if t.has_alnum() {
        What::Word
    } else {
        What::Punct
    };
    push(what, t.start, 1)
}

/// A kind, batch, complete or tag word written as two tokens: `Dual
/// Audio`, `OVA 2`, `OVA 01-03`, `H.264` in a dotted name.
fn two_word(t: &Token, next: &Token) -> Option<What> {
    // A kind and a range as written: `norm` drops the dash, which would
    // make `01-03` into `0103`.
    if let Some((kind, Some(spec))) = kind_of(&format!("{}{}", t.norm, next.key)) {
        return Some(What::KindNumber(kind, spec));
    }
    // The next token may carry a dashed suffix: `H.264-Group` in a
    // dotted name is `h` and `264-group`.
    let head = next
        .key
        .split('-')
        .next()
        .unwrap_or_default()
        .replace('.', "");
    [next.norm.as_str(), head.as_str()]
        .into_iter()
        .find_map(|second| word_of(&format!("{}{second}", t.norm)))
}

/// A kind, batch, complete or tag word.
fn word_of(norm: &str) -> Option<What> {
    if let Some((kind, number)) = kind_of(norm) {
        return Some(match number {
            Some(spec) => What::KindNumber(kind, spec),
            None => What::Kind(kind),
        });
    }
    match norm {
        "batch" => return Some(What::Batch),
        "complete" => return Some(What::Complete),
        _ => {}
    }
    tag_of(norm).map(|(hit, more)| What::Tag(hit, more, !TITLE_WORDS.contains(&norm)))
}

/// `s01e02`, `s01e02v2`, `s01e01-e03`, `s01e01e02`, `s01e01-s01e03`.
fn season_episode(key: &str) -> Option<What> {
    let (season, ep) = season_prefix(key)?;
    let ep = spec(ep, true).or_else(|| {
        // `s01e01-s01e03`: a range within one season.
        let (first, last) = ep.split_once(['-', '~'])?;
        let (again, last) = season_prefix(last)?;
        (again == season)
            .then(|| spec(&format!("{first}-{last}"), true))
            .flatten()
    })?;
    let season = Season {
        start: season,
        end: season,
        confidence: Confidence::High,
    };
    Some(What::SeasonEpisode(season, ep))
}

/// `s01e` at the start of `key`: the season, and the rest.
fn season_prefix(key: &str) -> Option<(u32, &str)> {
    let rest = key.strip_prefix('s')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&digits) {
        return None;
    }
    Some((
        rest[..digits].parse().ok()?,
        rest[digits..].strip_prefix('e')?,
    ))
}

/// `Vol 2`, `Vol.2`, `Vol. 2`, `Volume 1-3`, `Vols 1-3`, and how many
/// tokens it used. The number is required: a bare `Volume` is a word.
fn volume_marker(key: &str, next: Option<&Token>) -> Option<(What, usize)> {
    const WORDS: &[&str] = &["volumes", "volume", "vols", "vol"];
    let word = WORDS.iter().find(|w| key.starts_with(*w))?;
    let rest = &key[word.len()..];
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    let ((a, b), used) = if rest.is_empty() {
        (season_range(&next?.key)?, 2)
    } else {
        (season_range(rest)?, 1)
    };
    Some((What::Volume(a, b), used))
}

/// `E02`, `EP02`, `Ep.2`, `Ep 2`, `Episode 2`, `Episodes 1-12`, `#2`,
/// and how many tokens it used.
fn episode_marker(key: &str, next: Option<&Token>) -> Option<(What, usize)> {
    const WORDS: &[&str] = &["episodes", "episode", "eps", "ep"];
    for word in WORDS {
        if let Some(rest) = key.strip_prefix(word) {
            let rest = rest.strip_prefix('.').unwrap_or(rest);
            if rest.is_empty() {
                let spec = spec(&next?.key, false)?;
                return Some((What::Episode(spec, Confidence::High), 2));
            }
            if let Some(spec) = spec(rest, true) {
                let confidence = if spec.padded || word.len() > 2 {
                    Confidence::High
                } else {
                    Confidence::Medium
                };
                return Some((What::Episode(spec, confidence), 1));
            }
        }
    }
    if let Some(rest) = key.strip_prefix('#') {
        return Some((What::Episode(spec(rest, false)?, Confidence::Medium), 1));
    }
    let spec = spec(key.strip_prefix('e')?, true)?;
    let confidence = if spec.padded {
        Confidence::High
    } else {
        Confidence::Medium
    };
    Some((What::Episode(spec, confidence), 1))
}

/// Where the chosen episode came from.
#[derive(Clone, Copy)]
struct Chosen {
    item: usize,
    parsed: Parsed,
    version: Option<u8>,
    season: Option<Season>,
}

fn assemble(
    chars: &[char],
    bracket_of: &[Option<usize>],
    tokens: &[Token],
    items: &[Item],
    group: Option<String>,
    crc32: Option<u32>,
) -> AnimeRelease {
    let chosen = choose_episode(tokens, items);
    // Words outside brackets count from where the title ends.
    let title_end = title_end(chars, bracket_of, items, chosen);
    let counts = |item: &Item| item.bracket.is_some() || item.start >= title_end;

    let mut release = AnimeRelease {
        title: clean_title(&chars[..title_end], &bracket_of[..title_end]),
        group,
        crc32,
        ..AnimeRelease::default()
    };
    if let Some(c) = chosen {
        release.episodes = Some(c.parsed);
        release.version = c.version;
        release.season = c.season;
    }
    if release.season.is_none() {
        release.season = first_season(items);
    }

    let mut kind = None;
    let mut unknown_seen: Vec<String> = Vec::new();
    for item in items.iter().filter(|item| counts(item)) {
        match item.what {
            What::Kind(k) | What::KindNumber(k, _) => {
                kind.get_or_insert(k);
            }
            What::Batch => release.batch = true,
            What::Complete => release.complete = true,
            What::Tag(hit, more, _) => {
                apply(&mut release.tags, hit);
                if let Some(more) = more {
                    apply(&mut release.tags, more);
                }
            }
            What::Version(v) => {
                release.version.get_or_insert(v);
            }
            What::Part(p) => {
                release.part.get_or_insert(p);
            }
            What::Volume(a, b) => {
                release.volumes.get_or_insert((a, b));
            }
            What::Word if item.bracket.is_some() => {
                let text = tokens[item.first]
                    .text
                    .trim_matches(|c: char| !c.is_alphanumeric());
                let lower = text.to_lowercase();
                if release.tags.unknown.len() < MAX_UNKNOWN
                    && !text.is_empty()
                    && text.chars().count() <= MAX_UNKNOWN_LEN
                    && !unknown_seen.contains(&lower)
                {
                    unknown_seen.push(lower);
                    release.tags.unknown.push(text.to_owned());
                }
            }
            _ => {}
        }
    }
    release.kind = kind.unwrap_or_default();
    release.tags.audio.sort_unstable();
    release.tags.audio.dedup();
    release.tags.subtitles.sort_unstable();
    release.tags.subtitles.dedup();
    release
}

/// Where the title ends, in chars: at the first marker or technical tag
/// outside brackets, or at the chosen episode, and before the kind and
/// tag words that end it when some title is left before them.
fn title_end(
    chars: &[char],
    bracket_of: &[Option<usize>],
    items: &[Item],
    chosen: Option<Chosen>,
) -> usize {
    let outside = |item: &Item| item.bracket.is_none();

    // The title ends at the first marker or technical tag outside
    // brackets, or at the chosen episode.
    let mut title_end = chars.len();
    for item in items.iter().filter(|item| outside(item)) {
        let ends = match item.what {
            What::Season(_)
            | What::SeasonEpisode(..)
            | What::Episode(..)
            | What::Part(_)
            | What::Volume(..)
            | What::KindNumber(..) => true,
            What::Tag(_, _, technical) => technical,
            _ => false,
        };
        if ends {
            title_end = title_end.min(item.start);
            break;
        }
    }
    if let Some(c) = chosen
        && outside(&items[c.item])
    {
        let mut at = items[c.item].start;
        if c.item > 0 && matches!(items[c.item - 1].what, What::Sep) && outside(&items[c.item - 1])
        {
            at = items[c.item - 1].start;
        }
        title_end = title_end.min(at);
    }

    // Kind, version and tag words that end the title count, when some title is
    // left before them.
    let mut run = title_end;
    for item in items
        .iter()
        .rev()
        .filter(|item| outside(item) && item.start < title_end)
    {
        match item.what {
            What::Kind(_)
            | What::Batch
            | What::Complete
            | What::Version(_)
            | What::Tag(_, _, true)
            | What::Channels
            | What::The
            | What::Sep
            | What::Punct => run = item.start,
            _ => break,
        }
    }
    if run < title_end
        && chars[..run]
            .iter()
            .zip(bracket_of)
            .any(|(c, b)| b.is_none() && c.is_alphanumeric())
    {
        title_end = run;
    }
    title_end
}

/// The first season item outside brackets, else the first inside.
fn first_season(items: &[Item]) -> Option<Season> {
    let season = |item: &Item| match item.what {
        What::Season(s) => Some(s),
        _ => None,
    };
    items
        .iter()
        .filter(|item| item.bracket.is_none())
        .find_map(season)
        .or_else(|| items.iter().find_map(season))
}

fn apply(tags: &mut Tags, hit: Hit) {
    match hit {
        Hit::Resolution(r) => {
            tags.resolution.get_or_insert(r);
        }
        Hit::Video(v) => {
            tags.video.get_or_insert(v);
        }
        Hit::Bits(b) => {
            tags.bit_depth.get_or_insert(b);
        }
        Hit::Audio(a) => tags.audio.push(a),
        Hit::Tracks(t) => {
            tags.audio_tracks.get_or_insert(t);
        }
        Hit::Subs(s) => tags.subtitles.push(s),
        Hit::Source(s) => {
            tags.source.get_or_insert(s);
        }
    }
}

/// Picks the episode, in the order the module documentation gives.
fn choose_episode(tokens: &[Token], items: &[Item]) -> Option<Chosen> {
    let chosen = |k: usize, spec: Spec, confidence: Confidence, season: Option<Season>| Chosen {
        item: k,
        parsed: Parsed {
            range: spec.range,
            confidence,
        },
        version: spec.version,
        season,
    };
    let in_order = |inside: bool| {
        let here = move |item: &Item| item.bracket.is_some() == inside;
        let pair = items
            .iter()
            .enumerate()
            .find_map(|(k, item)| match item.what {
                What::SeasonEpisode(s, spec) if here(item) => {
                    Some(chosen(k, spec, Confidence::High, Some(s)))
                }
                _ => None,
            });
        let marker = || {
            items
                .iter()
                .enumerate()
                .find_map(|(k, item)| match item.what {
                    What::Episode(spec, c) if here(item) => Some(chosen(k, spec, c, None)),
                    _ => None,
                })
        };
        let after_sep = || {
            (!inside)
                .then(|| {
                    items.windows(2).enumerate().find_map(|(k, pair)| {
                        match (pair[0].what, pair[1].what) {
                            (What::Sep, What::Number(mut spec))
                                if here(&pair[0]) && here(&pair[1]) =>
                            {
                                spec = spaced_range(tokens, &items[k + 2..], spec);
                                let c = if spec.padded {
                                    Confidence::High
                                } else {
                                    Confidence::Medium
                                };
                                Some(chosen(k + 1, spec, c, None))
                            }
                            _ => None,
                        }
                    })
                })
                .flatten()
        };
        let kind_number = || {
            items
                .iter()
                .enumerate()
                .find_map(|(k, item)| match item.what {
                    What::KindNumber(_, spec) if here(item) => {
                        Some(chosen(k, spec, Confidence::Medium, None))
                    }
                    _ => None,
                })
        };
        pair.or_else(marker).or_else(after_sep).or_else(kind_number)
    };
    in_order(false)
        .or_else(|| in_order(true))
        .or_else(|| {
            bracket_number(items).map(|(k, spec)| chosen(k, spec, Confidence::Medium, None))
        })
        .or_else(|| {
            let bare: Vec<(usize, Spec)> = items
                .iter()
                .enumerate()
                .filter_map(|(k, item)| match item.what {
                    What::Number(spec) if item.bracket.is_none() && !spec.is_year() => {
                        Some((k, spec))
                    }
                    _ => None,
                })
                .collect();
            let confidence = if bare.len() == 1 {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            bare.last()
                .map(|&(k, spec)| chosen(k, spec, confidence, None))
        })
}

/// `spec` extended to a range when ` ~ ` and a larger number follow it
/// (`01 ~ 12`). A spaced `-` is a separator instead: `- 01 - Title`.
fn spaced_range(tokens: &[Token], rest: &[Item], spec: Spec) -> Spec {
    if let [tilde, end, ..] = rest
        && tilde.bracket.is_none()
        && end.bracket.is_none()
        && tokens[tilde.first].key == "~"
        && let What::Number(end) = end.what
        && !spec.range.is_range()
        && end.range.start > spec.range.start
        && !end.range.is_range()
    {
        return Spec {
            range: NumberRange {
                start: spec.range.start,
                end: end.range.start,
            },
            version: end.version.or(spec.version),
            ..spec
        };
    }
    spec
}

/// A bracket whose only number is an episode or range, beside known
/// words at most: `(01-12)`, `[03v2]`, `(01-24 BD 1080p)`. A decimal or
/// a year does not count unless it is alone, and neither counts then.
fn bracket_number(items: &[Item]) -> Option<(usize, Spec)> {
    let mut k = 0;
    while k < items.len() {
        let Some(bracket) = items[k].bracket else {
            k += 1;
            continue;
        };
        let end = k + items[k..]
            .iter()
            .take_while(|item| item.bracket == Some(bracket))
            .count();
        let inside = &items[k..end];
        let numbers: Vec<(usize, Spec)> = inside
            .iter()
            .enumerate()
            .filter_map(|(j, item)| match item.what {
                What::Number(spec) => Some((k + j, spec)),
                _ => None,
            })
            .collect();
        let only_known = inside
            .iter()
            .all(|item| !matches!(item.what, What::Word | What::Sep));
        if let [(at, spec)] = numbers.as_slice()
            && only_known
            && !spec.is_year()
            && spec.digits <= 4
            && (inside.len() == 1 || !spec.decimal)
        {
            return Some((*at, *spec));
        }
        k = end;
    }
    None
}

/// The title text: brackets left out, spaces collapsed, separators
/// trimmed. None when no letter or digit is left.
fn clean_title(chars: &[char], bracket_of: &[Option<usize>]) -> Option<String> {
    let kept: String = chars
        .iter()
        .zip(bracket_of)
        .filter(|(_, b)| b.is_none())
        .map(|(c, _)| *c)
        .collect();
    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c.is_whitespace() || "-.,:;#~|+".contains(c));
    trimmed
        .chars()
        .any(char::is_alphanumeric)
        .then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(whole: u32) -> Number {
        Number::whole(whole)
    }

    #[test]
    fn specs() {
        let s = spec("03v2", false).unwrap();
        assert_eq!(
            (s.range.start, s.range.end, s.version),
            (n(3), n(3), Some(2))
        );
        let s = spec("01-12", false).unwrap();
        assert_eq!((s.range.start, s.range.end), (n(1), n(12)));
        assert!(spec("12-01", false).is_none());
        assert!(spec("01e02", false).is_none());
        let s = spec("01e02", true).unwrap();
        assert_eq!(s.range.end, n(2));
        let s = spec("12.5", false).unwrap();
        assert_eq!(s.range.start.to_string(), "12.5");
        assert!(s.decimal);
        assert!(spec("1234567890", false).is_none());
        assert!(spec("3x", false).is_none());
    }

    #[test]
    fn small_readers() {
        assert_eq!(resolution_of("1080p"), Some(Resolution::P1080));
        assert_eq!(resolution_of("1920x1080"), Some(Resolution::P1080));
        assert_eq!(resolution_of("4k"), Some(Resolution::P2160));
        assert_eq!(resolution_of("900p"), Some(Resolution::Other(900)));
        assert_eq!(resolution_of("99p"), None);
        assert_eq!(roman("iv"), Some(4));
        assert_eq!(roman("v"), None);
        assert_eq!(ordinal("2nd"), Some(2));
        assert_eq!(ordinal("third"), Some(3));
        assert_eq!(ordinal("2x"), None);
        assert_eq!(season_range("1-s3"), Some((1, 3)));
        assert_eq!(season_range("3-1"), None);
        assert_eq!(
            crc_of(&"ABCD1234".chars().collect::<Vec<_>>()),
            Some(0xABCD_1234)
        );
        assert_eq!(crc_of(&"ABCD123".chars().collect::<Vec<_>>()), None);
        assert_eq!(
            kind_of("sp01").map(|(k, s)| (k, s.map(|s| s.range.start))),
            Some((Kind::Special, Some(n(1))))
        );
        assert_eq!(kind_of("specialx"), None);
        assert_eq!(kind_of("movie2024"), None);
    }

    /// Boundaries a mutation pass left open.
    #[test]
    fn reader_boundaries() {
        // Versions have one or two digits.
        assert!(spec("03v123", false).is_none());
        // A range may start and end on the same number.
        let s = spec("05-05", false).unwrap();
        assert_eq!((s.range.start, s.range.end), (n(5), n(5)));
        assert_eq!(season_range("2-2"), Some((2, 2)));
        assert_eq!(ordinal("100th"), None);
        assert_eq!(season_prefix("s1000e01"), None);
        assert_eq!(season_prefix("s100e01"), Some((100, "01")));
        assert_eq!(resolution_of("99x480"), None);
        assert_eq!(Resolution::from_height(143), None);
        assert_eq!(Resolution::from_height(144), Some(Resolution::Other(144)));
        for r in [
            Resolution::P480,
            Resolution::P576,
            Resolution::P720,
            Resolution::P1080,
            Resolution::P1440,
            Resolution::P2160,
        ] {
            assert_eq!(Resolution::from_height(r.height()), Some(r));
        }
        let season = |start, end| Season {
            start,
            end,
            confidence: Confidence::High,
        };
        assert!(!season(2, 2).is_range());
        assert!(season(1, 3).is_range());
    }

    #[test]
    fn dotted_names_keep_decimals() {
        let chars: Vec<char> = "a.12.5.b".chars().collect();
        assert!(!keeps_dot(&chars, 1));
        assert!(keeps_dot(&chars, 4));
        let chars: Vec<char> = "s01e01.1080p".chars().collect();
        assert!(!keeps_dot(&chars, 6));
        // Up to two digits after the dot, then a dash may follow.
        let chars: Vec<char> = "a.1.234.b".chars().collect();
        assert!(!keeps_dot(&chars, 3));
        let chars: Vec<char> = "a.12.5-x".chars().collect();
        assert!(keeps_dot(&chars, 4));
    }
}
