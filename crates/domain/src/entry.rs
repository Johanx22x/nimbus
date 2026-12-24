// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Editing the user's own list entry for a work: the fields, their
//! values, the edits queued for the tracker and the questions both sides
//! changing one field raise (ADR 0016, entry fields).
//!
//! Every edit is absolute: it names one field and the value it should
//! have, with the value the tracker had when the user first changed it
//! (its **base**). A later edit of the same field replaces the value and
//! keeps the base, and an edit back to the base is no edit at all. At
//! send time the base tells a change made on the tracker from a stale
//! value: see [`decide`].
//!
//! Scores are kept in the account's own score format ([`FormatScore`]),
//! exactly as the user picked them. The tracker shows them in that
//! format, so the format's own value is what is shown and sent; the
//! 100-point copy ([`FormatScore::to_points`]) is only for sorting, and
//! for a score whose format changed meanwhile.

use std::collections::BTreeSet;
use std::fmt;

use crate::ParseError;
use crate::library::MediaKind;
use crate::time::Timestamp;
use crate::tracker::{ListStatus, RemoteId};

/// Longest note accepted, in characters: the editor's limit, well
/// under the tracker's documented 6000.
pub const MAX_NOTES: usize = 2_000;

/// Highest progress accepted when the work's length is not known.
pub const MAX_COUNT: u32 = 100_000;

/// Highest repeat count: the tracker's documented maximum.
pub const MAX_REPEAT: u32 = 1_000;

// ---------------------------------------------------------------------------
// Scores.

/// The scale an account scores on, as its tracker settings say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ScoreFormat {
    /// Whole numbers, 1 to 100.
    Point100,
    /// One decimal, 0.1 to 10.0.
    Point10Decimal,
    /// Whole numbers, 1 to 10.
    Point10,
    /// Stars, 1 to 5.
    Point5,
    /// Three faces: 1 disliked, 2 neutral, 3 liked.
    Point3,
}

/// The three faces of [`ScoreFormat::Point3`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Smiley {
    /// 1.
    Disliked,
    /// 2.
    Neutral,
    /// 3.
    Liked,
}

impl ScoreFormat {
    /// Every format.
    pub const ALL: [Self; 5] = [
        Self::Point100,
        Self::Point10Decimal,
        Self::Point10,
        Self::Point5,
        Self::Point3,
    ];

    /// Stable lowercase name, used when a score is stored.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Point100 => "point100",
            Self::Point10Decimal => "point10decimal",
            Self::Point10 => "point10",
            Self::Point5 => "point5",
            Self::Point3 => "point3",
        }
    }

    /// The highest score, in tenths of the format's unit.
    #[must_use]
    pub const fn max_tenths(self) -> u16 {
        match self {
            Self::Point100 => 1_000,
            Self::Point10Decimal | Self::Point10 => 100,
            Self::Point5 => 50,
            Self::Point3 => 30,
        }
    }

    /// The smallest difference between two scores, in tenths: 1 for the
    /// decimal format (one decimal place), a whole unit for the others.
    #[must_use]
    pub const fn grain_tenths(self) -> u16 {
        match self {
            Self::Point10Decimal => 1,
            _ => 10,
        }
    }

    /// What one press of a stepper adds or takes, in tenths: half a
    /// point for the decimal format (the design's steps of 0.5; any one
    /// decimal can still be typed), a whole unit for the others.
    #[must_use]
    pub const fn step_tenths(self) -> u16 {
        match self {
            Self::Point10Decimal => 5,
            _ => 10,
        }
    }

    /// Reads a score typed in this format. A dot or a comma is the
    /// decimal mark; the value rounds half up to the format's grain (8.55
    /// is 8.6 in the decimal format, 8.5 is 9 in a whole-number one).
    /// `0` and an empty text mean no score (`Ok(None)`).
    ///
    /// # Errors
    ///
    /// [`ParseError`] for text that is not a number, or a number above
    /// the format's highest score.
    pub fn parse(self, input: &str) -> Result<Option<FormatScore>, ParseError> {
        let bad = || ParseError::new("score", input);
        let text = input.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let (whole, frac) = match text.find(['.', ',']) {
            Some(i) => (&text[..i], &text[i + 1..]),
            None => (text, ""),
        };
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if (whole.is_empty() && frac.is_empty()) || !digits(whole) || !digits(frac) {
            return Err(bad());
        }
        if whole.len() > 4 {
            return Err(bad());
        }
        let whole: u32 = if whole.is_empty() {
            0
        } else {
            whole.parse().map_err(|_| bad())?
        };
        // Hundredths, from the first two decimals. Cutting the rest off
        // never changes a half-up rounding to a grain of whole tenths.
        let mut hundredths = whole * 100;
        let mut f = frac.bytes();
        for scale in [10, 1] {
            if let Some(d) = f.next() {
                hundredths += u32::from(d - b'0') * scale;
            }
        }
        let grain = u32::from(self.grain_tenths()) * 10;
        let rest = hundredths % grain;
        let mut rounded = hundredths - rest;
        if rest * 2 >= grain {
            rounded += grain;
        }
        let tenths = rounded / 10;
        if tenths == 0 {
            return Ok(None);
        }
        let tenths = u16::try_from(tenths).map_err(|_| bad())?;
        FormatScore::new(self, tenths).map(Some).ok_or_else(bad)
    }
}

impl std::str::FromStr for ScoreFormat {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|f| f.as_str() == s)
            .ok_or_else(|| ParseError::new("score format", s))
    }
}

/// A score in one format, exactly as the user picked it or the tracker
/// showed it, in tenths of the format's unit: 8.5 in the decimal format
/// is 85, 4 stars are 40, 85 of 100 is 850. Never zero: no score is
/// `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FormatScore {
    format: ScoreFormat,
    tenths: u16,
}

impl FormatScore {
    /// A score of `tenths` in `format`; `None` for zero, a value above
    /// the format's highest, or one off its grain (8.5 in a whole-number
    /// format).
    #[must_use]
    pub fn new(format: ScoreFormat, tenths: u16) -> Option<Self> {
        let ok = tenths > 0
            && tenths <= format.max_tenths()
            && tenths.is_multiple_of(format.grain_tenths());
        ok.then_some(Self { format, tenths })
    }

    /// A score of `value` whole units: 85 points, 8 of 10, 4 stars, 2
    /// (neutral). `None` as [`FormatScore::new`].
    #[must_use]
    pub fn units(format: ScoreFormat, value: u16) -> Option<Self> {
        Self::new(format, value.checked_mul(10)?)
    }

    /// The score the tracker sends as a number in `format` (8.5, 85, 4),
    /// to the nearest tenth. `None` for 0 (no score) or a value that is
    /// not a score in that format.
    #[must_use]
    pub fn from_value(format: ScoreFormat, value: f64) -> Option<Self> {
        if !value.is_finite() || value <= 0.0 || value > 100.0 {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the range is checked first"
        )]
        let tenths = (value * 10.0).round() as u16;
        Self::new(format, tenths)
    }

    /// The format.
    #[must_use]
    pub const fn format(self) -> ScoreFormat {
        self.format
    }

    /// The value, in tenths of the format's unit.
    #[must_use]
    pub const fn tenths(self) -> u16 {
        self.tenths
    }

    /// The value as a number in its format, as the tracker takes it: 8.5,
    /// 85, 4.
    #[must_use]
    pub fn value(self) -> f64 {
        f64::from(self.tenths) / 10.0
    }

    /// The face of a three-face score.
    #[must_use]
    pub fn smiley(self) -> Option<Smiley> {
        match (self.format, self.tenths) {
            (ScoreFormat::Point3, 10) => Some(Smiley::Disliked),
            (ScoreFormat::Point3, 20) => Some(Smiley::Neutral),
            (ScoreFormat::Point3, 30) => Some(Smiley::Liked),
            _ => None,
        }
    }

    /// The 100-point copy of this score, 1 to 100, for sorting and
    /// comparing scores of different formats: the decimal format times
    /// ten, whole tens for 10 points, 10, 30, 50, 70, 90 for the stars
    /// and 35, 60, 85 for the faces.
    ///
    /// The tracker's own conversion is not documented; these are the
    /// values other open-source clients use, and
    /// [`FormatScore::from_points`] reads each of them back as the score
    /// it came from. The tracker shows the score in the account's own
    /// format, which is what the app shows and sends, so this copy never
    /// decides what the user sees on the tracker.
    #[must_use]
    pub fn to_points(self) -> u8 {
        let points = match self.format {
            ScoreFormat::Point100 => self.tenths / 10,
            ScoreFormat::Point10Decimal | ScoreFormat::Point10 => self.tenths,
            ScoreFormat::Point5 => self.tenths * 2 - 10,
            ScoreFormat::Point3 => match self.tenths {
                10 => 35,
                20 => 60,
                _ => 85,
            },
        };
        u8::try_from(points.min(100)).unwrap_or(100)
    }

    /// The score a 100-point value shows as in `format`, by the same
    /// open client's rules as [`FormatScore::to_points`]: the decimal
    /// format is the value over ten; 10 points is the value over ten,
    /// rounded down, never below 1; stars are 1 below 30, 2 below 50, 3
    /// below 70, 4 below 90, else 5; faces are disliked below 36, neutral
    /// below 61, else liked. `None` for 0 (no score) or above 100.
    #[must_use]
    pub fn from_points(format: ScoreFormat, points: u8) -> Option<Self> {
        if points == 0 || points > 100 {
            return None;
        }
        let p = u16::from(points);
        let units = match format {
            ScoreFormat::Point100 => p,
            ScoreFormat::Point10Decimal => return Self::new(format, p),
            ScoreFormat::Point10 => (p / 10).max(1),
            ScoreFormat::Point5 => match p {
                ..30 => 1,
                30..50 => 2,
                50..70 => 3,
                70..90 => 4,
                _ => 5,
            },
            ScoreFormat::Point3 => match p {
                ..36 => 1,
                36..61 => 2,
                _ => 3,
            },
        };
        Self::units(format, units)
    }

    /// The same score in `format`: unchanged in its own format, else
    /// through the 100-point copy.
    #[must_use]
    pub fn in_format(self, format: ScoreFormat) -> Option<Self> {
        if format == self.format {
            Some(self)
        } else {
            Self::from_points(format, self.to_points())
        }
    }

    /// One stepper press up or down from `score` in `format`
    /// ([`ScoreFormat::step_tenths`]), within the format; down from the
    /// lowest score is no score.
    #[must_use]
    pub fn stepped(score: Option<Self>, format: ScoreFormat, up: bool) -> Option<Self> {
        let now = score
            .and_then(|s| s.in_format(format))
            .map_or(0, Self::tenths);
        let step = format.step_tenths();
        let next = if up {
            now.saturating_add(step).min(format.max_tenths())
        } else {
            now.saturating_sub(step)
        };
        Self::new(format, next)
    }
}

impl fmt::Display for FormatScore {
    /// The score as the tracker writes it: `85`, `8.5`, `8`, `4`, `2`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.format {
            ScoreFormat::Point10Decimal => {
                write!(f, "{}.{}", self.tenths / 10, self.tenths % 10)
            }
            _ => write!(f, "{}", self.tenths / 10),
        }
    }
}

// ---------------------------------------------------------------------------
// Dates.

/// A date the user may know only in part: a year, a year and month, a
/// whole date, or a month (and day) without its year, as the tracker
/// allows. A day needs its month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FuzzyDate {
    year: Option<u16>,
    month: Option<u8>,
    day: Option<u8>,
}

impl FuzzyDate {
    /// A checked date.
    ///
    /// # Errors
    ///
    /// [`ParseError`] for a year outside 1900 to 2200, a month outside 1
    /// to 12, a day the month does not have, or a day without a month.
    pub fn new(year: u16, month: Option<u8>, day: Option<u8>) -> Result<Self, ParseError> {
        Self::partial(Some(year), month, day)
    }

    /// A checked date whose year may be unknown; it then needs a month.
    ///
    /// # Errors
    ///
    /// As [`FuzzyDate::new`], and for a date with neither year nor month.
    pub fn partial(
        year: Option<u16>,
        month: Option<u8>,
        day: Option<u8>,
    ) -> Result<Self, ParseError> {
        let bad = || ParseError::new("date", &format!("{year:?}-{month:?}-{day:?}"));
        if year.is_some_and(|y| !(1900..=2200).contains(&y)) || (year.is_none() && month.is_none())
        {
            return Err(bad());
        }
        // Without a year, the 29th of February may be any leap year's.
        let leap = year.unwrap_or(2000);
        match (month, day) {
            (None, Some(_)) => return Err(bad()),
            (Some(m), _) if !(1..=12).contains(&m) => return Err(bad()),
            (Some(m), Some(d)) if d == 0 || d > days_in_month(leap, m) => return Err(bad()),
            _ => {}
        }
        Ok(Self { year, month, day })
    }

    /// A whole date.
    ///
    /// # Errors
    ///
    /// As [`FuzzyDate::new`].
    pub fn ymd(year: u16, month: u8, day: u8) -> Result<Self, ParseError> {
        Self::new(year, Some(month), Some(day))
    }

    /// A date as the tracker sends it, any part possibly missing: `None`
    /// with no part, or when the parts do not make a date; a day without
    /// its month is dropped. A month without its year is kept: it is a
    /// date the user set, not an empty one.
    #[must_use]
    pub fn from_parts(year: Option<u16>, month: Option<u8>, day: Option<u8>) -> Option<Self> {
        Self::partial(year, month, month.and(day)).ok()
    }

    /// The year, if known.
    #[must_use]
    pub const fn year(self) -> Option<u16> {
        self.year
    }

    /// The month, 1 to 12, if known.
    #[must_use]
    pub const fn month(self) -> Option<u8> {
        self.month
    }

    /// The day of the month, if known.
    #[must_use]
    pub const fn day(self) -> Option<u8> {
        self.day
    }
}

impl fmt::Display for FuzzyDate {
    /// `2026`, `2026-03` or `2026-03-02`; without a year, `--03` or
    /// `--03-02`, as ISO 8601 writes them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.year {
            Some(y) => write!(f, "{y:04}")?,
            None => write!(f, "-")?,
        }
        if let Some(m) = self.month {
            write!(f, "-{m:02}")?;
        }
        if let Some(d) = self.day {
            write!(f, "-{d:02}")?;
        }
        Ok(())
    }
}

impl std::str::FromStr for FuzzyDate {
    type Err = ParseError;

    /// Reads what [`fmt::Display`] writes.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || ParseError::new("date", s);
        let mut parts = s.split('-');
        let year = match parts.next().ok_or_else(bad)? {
            // `--MM`: the first part is empty, and so is the year's.
            "" if s.starts_with("--") => {
                parts.next();
                None
            }
            y => Some(y.parse().map_err(|_| bad())?),
        };
        let mut next = || -> Result<Option<u8>, ParseError> {
            parts
                .next()
                .map(|p| p.parse::<u8>().map_err(|_| bad()))
                .transpose()
        };
        let (month, day) = (next()?, next()?);
        if parts.next().is_some() {
            return Err(bad());
        }
        Self::partial(year, month, day)
    }
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// ---------------------------------------------------------------------------
// Fields and values.

/// One thing the user can change about their entry for a work, and the
/// two operations queued beside them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntryField {
    /// The list status.
    Status,
    /// Episodes or chapters.
    Progress,
    /// Volumes (manga).
    Volumes,
    /// The score.
    Score,
    /// When the user started.
    Started,
    /// When the user finished.
    Completed,
    /// Rewatches or rereads.
    Repeat,
    /// The user's notes.
    Notes,
    /// Hidden from other users.
    Private,
    /// Shown only in its custom lists, not in the status lists.
    Hidden,
    /// Membership of one custom list, by its exact name.
    List(String),
    /// The entry's removal: its own operation, not a field.
    Delete,
    /// The work is one of the user's favourites: its own operation, not
    /// part of the entry.
    Favourite,
}

impl EntryField {
    /// Stable key, used when an edit is stored: `status`, `progress`, ...,
    /// or `list:` and the list's name.
    #[must_use]
    pub fn key(&self) -> String {
        let s = match self {
            Self::Status => "status",
            Self::Progress => "progress",
            Self::Volumes => "volumes",
            Self::Score => "score",
            Self::Started => "started",
            Self::Completed => "completed",
            Self::Repeat => "repeat",
            Self::Notes => "notes",
            Self::Private => "private",
            Self::Hidden => "hidden",
            Self::Delete => "delete",
            Self::Favourite => "favourite",
            Self::List(name) => return format!("list:{name}"),
        };
        s.to_owned()
    }

    /// The field a stored key names.
    ///
    /// # Errors
    ///
    /// [`ParseError`] for a key [`EntryField::key`] never gives.
    pub fn from_key(key: &str) -> Result<Self, ParseError> {
        Ok(match key {
            "status" => Self::Status,
            "progress" => Self::Progress,
            "volumes" => Self::Volumes,
            "score" => Self::Score,
            "started" => Self::Started,
            "completed" => Self::Completed,
            "repeat" => Self::Repeat,
            "notes" => Self::Notes,
            "private" => Self::Private,
            "hidden" => Self::Hidden,
            "delete" => Self::Delete,
            "favourite" => Self::Favourite,
            other => match other.strip_prefix("list:") {
                Some(name) if !name.is_empty() => Self::List(name.to_owned()),
                _ => return Err(ParseError::new("entry field", key)),
            },
        })
    }

    /// Whether this is a field of the entry, sent in its one save: not
    /// the removal, not the favourite.
    #[must_use]
    pub fn in_entry(&self) -> bool {
        !matches!(self, Self::Delete | Self::Favourite)
    }
}

/// The value of one [`EntryField`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FieldValue {
    /// The status; `None` when the work is not in the lists.
    Status(Option<ListStatus>),
    /// Progress, volumes or repeats.
    Count(u32),
    /// The score; `None` is no score.
    Score(Option<FormatScore>),
    /// A start or finish date; `None` is no date.
    Date(Option<FuzzyDate>),
    /// The notes; empty is no notes.
    Text(String),
    /// Private, hidden, membership of one list, favourite, or a removal
    /// (`true`).
    Flag(bool),
    /// The base of a removal: the [`EntryValues::fingerprint`] of the
    /// entry as the user saw it when asking for the removal.
    Fingerprint(u64),
}

/// One change the user makes to their entry, as the screens ask for it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryChange {
    /// Set the list status.
    Status(ListStatus),
    /// Set episodes or chapters.
    Progress(u32),
    /// Set volumes (manga only).
    Volumes(u32),
    /// Set or clear the score.
    Score(Option<FormatScore>),
    /// Set or clear the start date.
    Started(Option<FuzzyDate>),
    /// Set or clear the finish date.
    Completed(Option<FuzzyDate>),
    /// Set the number of rewatches or rereads.
    Repeat(u32),
    /// Set the notes; empty clears them.
    Notes(String),
    /// Hide the entry from other users, or not.
    Private(bool),
    /// Hide the entry from the status lists, or not.
    Hidden(bool),
    /// Put the entry in a custom list, or take it out.
    List {
        /// The list's exact name.
        name: String,
        /// In the list.
        member: bool,
    },
}

impl EntryChange {
    /// The field it changes.
    #[must_use]
    pub fn field(&self) -> EntryField {
        match self {
            Self::Status(_) => EntryField::Status,
            Self::Progress(_) => EntryField::Progress,
            Self::Volumes(_) => EntryField::Volumes,
            Self::Score(_) => EntryField::Score,
            Self::Started(_) => EntryField::Started,
            Self::Completed(_) => EntryField::Completed,
            Self::Repeat(_) => EntryField::Repeat,
            Self::Notes(_) => EntryField::Notes,
            Self::Private(_) => EntryField::Private,
            Self::Hidden(_) => EntryField::Hidden,
            Self::List { name, .. } => EntryField::List(name.clone()),
        }
    }

    /// The value it sets.
    #[must_use]
    pub fn value(&self) -> FieldValue {
        match self {
            Self::Status(s) => FieldValue::Status(Some(*s)),
            Self::Progress(n) | Self::Volumes(n) | Self::Repeat(n) => FieldValue::Count(*n),
            Self::Score(s) => FieldValue::Score(*s),
            Self::Started(d) | Self::Completed(d) => FieldValue::Date(*d),
            Self::Notes(t) => FieldValue::Text(t.clone()),
            Self::Private(b) | Self::Hidden(b) => FieldValue::Flag(*b),
            Self::List { member, .. } => FieldValue::Flag(*member),
        }
    }

    /// The change that sets `field` to `value`, if they go together.
    #[must_use]
    pub fn from_parts(field: &EntryField, value: &FieldValue) -> Option<Self> {
        use FieldValue as V;
        Some(match (field, value) {
            (EntryField::Status, V::Status(Some(s))) => Self::Status(*s),
            (EntryField::Progress, V::Count(n)) => Self::Progress(*n),
            (EntryField::Volumes, V::Count(n)) => Self::Volumes(*n),
            (EntryField::Repeat, V::Count(n)) => Self::Repeat(*n),
            (EntryField::Score, V::Score(s)) => Self::Score(*s),
            (EntryField::Started, V::Date(d)) => Self::Started(*d),
            (EntryField::Completed, V::Date(d)) => Self::Completed(*d),
            (EntryField::Notes, V::Text(t)) => Self::Notes(t.clone()),
            (EntryField::Private, V::Flag(b)) => Self::Private(*b),
            (EntryField::Hidden, V::Flag(b)) => Self::Hidden(*b),
            (EntryField::List(name), V::Flag(b)) => Self::List {
                name: name.clone(),
                member: *b,
            },
            _ => return None,
        })
    }
}

/// Every field of one entry, as one side has it. The default is a work
/// not in the lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryValues {
    /// `None` when the work is not in the lists.
    pub status: Option<ListStatus>,
    /// Episodes or chapters.
    pub progress: u32,
    /// Volumes; 0 for anime.
    pub volumes: u32,
    /// The score, in the account's format.
    pub score: Option<FormatScore>,
    /// The start date.
    pub started: Option<FuzzyDate>,
    /// The finish date.
    pub completed: Option<FuzzyDate>,
    /// Rewatches or rereads.
    pub repeat: u32,
    /// Notes; empty when there are none.
    pub notes: String,
    /// Hidden from other users.
    pub private: bool,
    /// Hidden from the status lists.
    pub hidden: bool,
    /// The custom lists it is in, by exact name.
    pub lists: BTreeSet<String>,
}

impl EntryValues {
    /// The value of `field`. The removal's value is the
    /// [`EntryValues::fingerprint`]; the favourite is not part of the
    /// entry and reads `false`.
    #[must_use]
    pub fn get(&self, field: &EntryField) -> FieldValue {
        match field {
            EntryField::Status => FieldValue::Status(self.status),
            EntryField::Progress => FieldValue::Count(self.progress),
            EntryField::Volumes => FieldValue::Count(self.volumes),
            EntryField::Score => FieldValue::Score(self.score),
            EntryField::Started => FieldValue::Date(self.started),
            EntryField::Completed => FieldValue::Date(self.completed),
            EntryField::Repeat => FieldValue::Count(self.repeat),
            EntryField::Notes => FieldValue::Text(self.notes.clone()),
            EntryField::Private => FieldValue::Flag(self.private),
            EntryField::Hidden => FieldValue::Flag(self.hidden),
            EntryField::List(name) => FieldValue::Flag(self.lists.contains(name)),
            EntryField::Delete => FieldValue::Fingerprint(self.fingerprint()),
            EntryField::Favourite => FieldValue::Flag(false),
        }
    }

    /// Applies one change.
    pub fn apply(&mut self, change: &EntryChange) {
        match change {
            EntryChange::Status(s) => self.status = Some(*s),
            EntryChange::Progress(n) => self.progress = *n,
            EntryChange::Volumes(n) => self.volumes = *n,
            EntryChange::Score(s) => self.score = *s,
            EntryChange::Started(d) => self.started = *d,
            EntryChange::Completed(d) => self.completed = *d,
            EntryChange::Repeat(n) => self.repeat = *n,
            EntryChange::Notes(t) => self.notes.clone_from(t),
            EntryChange::Private(b) => self.private = *b,
            EntryChange::Hidden(b) => self.hidden = *b,
            EntryChange::List { name, member } => {
                if *member {
                    self.lists.insert(name.clone());
                } else {
                    self.lists.remove(name);
                }
            }
        }
    }

    /// A stable digest of every field (FNV-1a over a fixed encoding), to
    /// tell whether the entry changed between asking for its removal and
    /// sending it. Stable across versions: it is stored. The score counts
    /// by its 100-point copy, so a change of format alone is no change.
    #[must_use]
    pub fn fingerprint(&self) -> u64 {
        let mut h = Fnv::default();
        h.str(self.status.map_or("-", ListStatus::as_str));
        h.u32(self.progress);
        h.u32(self.volumes);
        h.u32(self.score.map_or(0, |s| u32::from(s.to_points())));
        for d in [self.started, self.completed] {
            h.str(&d.map_or_else(String::new, |d| d.to_string()));
        }
        h.u32(self.repeat);
        h.str(&self.notes);
        h.u32(u32::from(self.private));
        h.u32(u32::from(self.hidden));
        h.u32(u32::try_from(self.lists.len()).unwrap_or(u32::MAX));
        for l in &self.lists {
            h.str(l);
        }
        h.0
    }
}

/// FNV-1a, 64 bits.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn bytes(&mut self, b: &[u8]) {
        for byte in b {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn u32(&mut self, n: u32) {
        self.bytes(&n.to_le_bytes());
    }

    fn str(&mut self, s: &str) {
        self.u32(u32::try_from(s.len()).unwrap_or(u32::MAX));
        self.bytes(s.as_bytes());
    }
}

/// What an edit needs to know of the work besides the entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkFacts {
    /// Episodes (anime) or chapters (manga), if known.
    pub total: Option<u32>,
    /// Volumes (manga), if known.
    pub volumes: Option<u32>,
    /// A manga: it has volumes.
    pub manga: bool,
}

/// Why an edit is refused before it is queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidEdit {
    /// A count above the work's known length, or above [`MAX_COUNT`] or
    /// [`MAX_REPEAT`].
    TooHigh,
    /// Volumes on an anime.
    NotManga,
    /// Notes longer than [`MAX_NOTES`] characters, or with a control
    /// character other than a line break or a tab.
    BadNotes,
    /// A list name that is not one of the account's lists.
    UnknownList,
    /// A score in another format than the account's.
    WrongFormat,
}

impl fmt::Display for InvalidEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooHigh => "the count is too high",
            Self::NotManga => "only manga have volumes",
            Self::BadNotes => "the notes are too long or hold control characters",
            Self::UnknownList => "no such list",
            Self::WrongFormat => "the score is not in the account's format",
        })
    }
}

impl std::error::Error for InvalidEdit {}

/// Checks one change against the work, the account's lists and its score
/// format (`None` when not known yet: a score is then refused).
///
/// # Errors
///
/// [`InvalidEdit`].
pub fn check(
    change: &EntryChange,
    work: WorkFacts,
    lists: &[String],
    format: Option<ScoreFormat>,
) -> Result<(), InvalidEdit> {
    let within = |n: u32, total: Option<u32>| n <= total.unwrap_or(MAX_COUNT).min(MAX_COUNT);
    match change {
        EntryChange::Progress(n) if !within(*n, work.total) => Err(InvalidEdit::TooHigh),
        EntryChange::Volumes(_) if !work.manga => Err(InvalidEdit::NotManga),
        EntryChange::Volumes(n) if !within(*n, work.volumes) => Err(InvalidEdit::TooHigh),
        EntryChange::Repeat(n) if *n > MAX_REPEAT => Err(InvalidEdit::TooHigh),
        EntryChange::Score(Some(s)) if Some(s.format()) != format => Err(InvalidEdit::WrongFormat),
        EntryChange::Notes(t)
            if t.chars().count() > MAX_NOTES
                || t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') =>
        {
            Err(InvalidEdit::BadNotes)
        }
        EntryChange::List { name, .. } if !lists.iter().any(|l| l == name) => {
            Err(InvalidEdit::UnknownList)
        }
        _ => Ok(()),
    }
}

/// The changes one edit comes to, its side effects included (approved
/// with the entry editor's design):
///
/// - Completed fills the finish date with `today` when it is empty, and
///   the progress (and a manga's volumes) to the known length when it is
///   lower.
/// - Current (watching, reading) fills the start date when it is empty.
/// - The first progress on a planned work makes it Current and fills the
///   start date when it is empty.
/// - Progress reaching the work's known length makes it Completed and
///   fills the finish date when it is empty (and the start date, when it
///   started from nothing); a rewatch completed so counts one more
///   repeat.
///
/// The tracker documents no side effects of its own, and open clients
/// all apply these on their side. So each one is its own change, queued
/// and sent explicitly with the edit: if the tracker fills a field by
/// itself, it finds it set already, and nothing is applied twice. `now`
/// is the entry as shown, pending edits included.
///
/// The first change is `change` itself; the rest are its side effects,
/// each sent only with it.
#[must_use]
pub fn with_side_effects(
    change: &EntryChange,
    now: &EntryValues,
    work: WorkFacts,
    today: FuzzyDate,
) -> Vec<EntryChange> {
    let mut out = vec![change.clone()];
    let change = change.clone();
    let start = now
        .started
        .is_none()
        .then_some(EntryChange::Started(Some(today)));
    let finish = now
        .completed
        .is_none()
        .then_some(EntryChange::Completed(Some(today)));
    match change {
        EntryChange::Status(ListStatus::Completed) if now.status != Some(ListStatus::Completed) => {
            // Finished means all of it, when its length is known.
            if let Some(t) = work.total.filter(|t| *t > now.progress) {
                out.push(EntryChange::Progress(t));
            }
            if let Some(v) = work.volumes.filter(|v| work.manga && *v > now.volumes) {
                out.push(EntryChange::Volumes(v));
            }
            out.extend(finish);
        }
        EntryChange::Status(ListStatus::Current) if now.status != Some(ListStatus::Current) => {
            out.extend(start);
        }
        EntryChange::Progress(n) if n > now.progress => {
            let finished = work.total.is_some_and(|t| t > 0 && n >= t);
            let status = now.status;
            let fresh = now.progress == 0 && matches!(status, None | Some(ListStatus::Planning));
            if finished && status != Some(ListStatus::Completed) {
                out.push(EntryChange::Status(ListStatus::Completed));
                if status == Some(ListStatus::Repeating) {
                    out.push(EntryChange::Repeat(
                        now.repeat.saturating_add(1).min(MAX_REPEAT),
                    ));
                }
                if fresh {
                    out.extend(start);
                }
                out.extend(finish);
            } else if fresh {
                out.push(EntryChange::Status(ListStatus::Current));
                out.extend(start);
            }
        }
        _ => {}
    }
    out
}

// ---------------------------------------------------------------------------
// Queued edits and questions.

/// The id of a queued entry edit; also its place in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EditId(i64);

impl EditId {
    /// Wraps a raw row id. Only storage should need this.
    #[must_use]
    pub const fn from_raw(raw: i64) -> Self {
        Self(raw)
    }

    /// The raw row id.
    #[must_use]
    pub const fn raw(self) -> i64 {
        self.0
    }
}

/// A work on the tracker, by kind and remote id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntryKey {
    /// Anime or manga.
    pub kind: MediaKind,
    /// The tracker's id of the work.
    pub id: RemoteId,
}

/// One edit waiting to be sent, for the account that owns the sync state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedEdit {
    /// Its id.
    pub id: EditId,
    /// The work.
    pub key: EntryKey,
    /// What it changes.
    pub field: EntryField,
    /// The value to set: `Flag(true)` for a removal.
    pub value: FieldValue,
    /// The tracker's value when the user first changed the field.
    pub base: FieldValue,
    /// Not sent before this time: a removal's undo window. `None` for a
    /// removal whose window ran out while the app was open.
    pub not_before: Option<Timestamp>,
    /// The field whose edit this one is a side effect of
    /// ([`with_side_effects`]); `None` for one the user made. It is sent
    /// only with its cause, and goes when its cause is dropped.
    pub cause: Option<EntryField>,
    /// When the user last changed the field.
    pub enqueued_at: Timestamp,
    /// Failed send attempts so far.
    pub attempts: u32,
    /// The last failure, for display.
    pub last_error: Option<String>,
}

/// A field this device and the tracker both changed, to different
/// values, since the last sync: only the user can settle it. Until then
/// that field's edit is held; the work's other edits still go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryConflict {
    /// The work.
    pub key: EntryKey,
    /// The field. [`EntryField::Delete`] is a removal asked for here
    /// while the tracker changed the entry: keeping this device's side
    /// removes it anyway, keeping the tracker's keeps the entry.
    pub field: EntryField,
    /// What both sides changed from.
    pub base: FieldValue,
    /// This device's value.
    pub device: FieldValue,
    /// When this device changed it.
    pub device_at: Timestamp,
    /// The tracker's value now. For a removal, the tracker's entry is in
    /// [`EntryConflict::tracker_entry`] and this is its fingerprint.
    pub tracker: FieldValue,
    /// The tracker's whole entry, for a removal's question: what the
    /// user would keep.
    pub tracker_entry: Option<EntryValues>,
    /// When the tracker last changed the entry, if it says.
    pub tracker_at: Option<Timestamp>,
}

/// What [`decide`] says about one field's edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Send this value.
    Send(FieldValue),
    /// The tracker already has what the edit wants, or more: nothing to
    /// send.
    Done,
    /// Both sides changed it differently: ask.
    Ask,
}

/// The three-way rule for one field (ADR 0016, entry fields), from its
/// base, this device's value and the tracker's now:
///
/// - the tracker has this device's value: done;
/// - only this device changed it (the tracker still has the base): send;
/// - both changed it: progress and volumes that both went up take the
///   higher (sent only when it is this device's); anything else asks,
///   repeats included (two rewatches counted apart are not one).
///
/// Two-valued fields (private, hidden, membership of one list) can never
/// ask: when both sides changed one, both changed it to the same value.
/// Status has rules of its own on top of this one, in the planner.
#[must_use]
pub fn decide(
    field: &EntryField,
    base: &FieldValue,
    device: &FieldValue,
    tracker: &FieldValue,
) -> Decision {
    if device == tracker {
        return Decision::Done;
    }
    if tracker == base {
        return Decision::Send(device.clone());
    }
    if let (
        EntryField::Progress | EntryField::Volumes,
        FieldValue::Count(b),
        FieldValue::Count(d),
        FieldValue::Count(t),
    ) = (field, base, device, tracker)
        && d > b
        && t > b
    {
        return if d > t {
            Decision::Send(device.clone())
        } else {
            Decision::Done
        };
    }
    if let (EntryField::Score, FieldValue::Score(d), FieldValue::Score(t)) =
        (field, device, tracker)
    {
        // The same score in another format is the same score.
        let points = |s: &Option<FormatScore>| s.map(FormatScore::to_points);
        if points(d) == points(t) {
            return Decision::Done;
        }
    }
    Decision::Ask
}

#[cfg(test)]
mod tests;
