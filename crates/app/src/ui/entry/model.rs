// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the entry controls show and do, without drawing anything: the
//! score in each of the account's five formats, the editor's draft of an
//! entry and the rules an edit follows on it, dates as typed, and how
//! many "In lists" chips fit on two lines.
//!
//! A score is held as 0–100 points everywhere here, as the tracker crate
//! holds it ([`tracker::Score`]); each format only changes how it is
//! shown, stepped and picked, as the design's score formats frame.

use tracker::{EntryDetails, ListEntry, ListStatus, PartialDate};

/// The score format of the signed-in account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ScoreFormat {
    /// 0 to 100, whole numbers.
    Point100,
    /// 0.0 to 10.0, in steps of 0.5: the default.
    #[default]
    Point10Decimal,
    /// 1 to 10.
    Point10,
    /// 1 to 5 stars.
    Point5,
    /// Disliked, Neutral, Liked.
    Point3,
}

/// One of the three faces of [`ScoreFormat::Point3`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// The lowest.
    Disliked,
    /// The middle.
    Neutral,
    /// The highest.
    Liked,
}

impl Face {
    /// The three, lowest first.
    pub const ALL: [Self; 3] = [Self::Disliked, Self::Neutral, Self::Liked];

    /// The points a click on the face sets.
    #[must_use]
    pub const fn points(self) -> u8 {
        match self {
            Self::Disliked => 20,
            Self::Neutral => 50,
            Self::Liked => 85,
        }
    }

    /// The face a score shows as.
    #[must_use]
    pub const fn of(points: u8) -> Self {
        if points >= 70 {
            Self::Liked
        } else if points >= 40 {
            Self::Neutral
        } else {
            Self::Disliked
        }
    }

    /// The message id of its name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disliked => "entry-score-disliked",
            Self::Neutral => "entry-score-neutral",
            Self::Liked => "entry-score-liked",
        }
    }
}

/// A button of the score control: what it shows and the points a click
/// on it sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreButton {
    /// What it shows: a number, a star, or a face's message id.
    pub label: ScoreLabel,
    /// The points it sets.
    pub points: u8,
    /// Whether it is lit for the current score.
    pub on: bool,
}

/// What a score button shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScoreLabel {
    /// A number, as text.
    Number(String),
    /// A star, filled or not.
    Star(bool),
    /// A face, with its name beside it.
    Face(Face),
}

/// Rounds `points / step` to the nearest whole number, halves up.
fn round_div(points: u8, step: u8) -> u8 {
    let (p, s) = (u16::from(points), u16::from(step));
    u8::try_from((p * 2 + s) / (s * 2)).unwrap_or(u8::MAX)
}

impl ScoreFormat {
    /// The five, in the order the design lists them.
    pub const ALL: [Self; 5] = [
        Self::Point100,
        Self::Point10Decimal,
        Self::Point10,
        Self::Point5,
        Self::Point3,
    ];

    /// The score as the header shows it: "85", "8.5", "9", "★★★★☆", or
    /// `None` for a face (drawn with its name) and for no score.
    #[must_use]
    pub fn text(self, points: Option<u8>) -> Option<String> {
        let p = points.filter(|p| *p > 0)?;
        Some(match self {
            Self::Point100 => p.to_string(),
            Self::Point10Decimal => {
                let halves = round_div(p, 5).max(1);
                format!("{}.{}", halves / 2, if halves % 2 == 1 { 5 } else { 0 })
            }
            Self::Point10 => round_div(p, 10).max(1).to_string(),
            Self::Point5 => {
                let n = usize::from(self.stars(p));
                format!("{}{}", "★".repeat(n), "☆".repeat(5 - n))
            }
            Self::Point3 => return None,
        })
    }

    /// The stars of `points` in the 5-star format, 1 to 5.
    #[must_use]
    pub fn stars(self, points: u8) -> u8 {
        round_div(points, 20).clamp(1, 5)
    }

    /// What follows the value in the header: " / 100", " / 10", or
    /// nothing.
    #[must_use]
    pub const fn out_of(self) -> Option<&'static str> {
        match self {
            Self::Point100 => Some("/ 100"),
            Self::Point10Decimal | Self::Point10 => Some("/ 10"),
            Self::Point5 | Self::Point3 => None,
        }
    }

    /// Whether the header puts a star before the value: the number
    /// formats do; stars and faces show themselves.
    #[must_use]
    pub const fn starred(self) -> bool {
        matches!(self, Self::Point100 | Self::Point10Decimal | Self::Point10)
    }

    /// The points one step of − or + moves: 1, or 0.5 on ten. `None` for
    /// the formats picked with one click.
    #[must_use]
    pub const fn step(self) -> Option<u8> {
        match self {
            Self::Point100 => Some(1),
            Self::Point10Decimal => Some(5),
            Self::Point10 | Self::Point5 | Self::Point3 => None,
        }
    }

    /// Whether the control is −, the value, + and a slider; else a row
    /// of buttons picked with one click.
    #[must_use]
    pub const fn stepped(self) -> bool {
        self.step().is_some()
    }

    /// `points` moved `steps` steps (negative is down), held to 0–100;
    /// 0 is no score. The formats without steps move one button.
    #[must_use]
    pub fn stepped_by(self, points: Option<u8>, steps: i32) -> Option<u8> {
        let p = i32::from(points.unwrap_or(0));
        let next = if let Some(step) = self.step() {
            let step = i32::from(step);
            // Back on the grid first, so 8.3 stepped up is 8.5.
            let on_grid = (p + step / 2) / step * step;
            on_grid + steps * step
        } else {
            let buttons = self.buttons(points);
            let lit = buttons.iter().rposition(|b| b.on);
            let ix = match lit {
                Some(ix) => i32::try_from(ix).unwrap_or(0) + steps,
                None if steps > 0 => steps - 1,
                None => -1,
            };
            if ix < 0 {
                return points;
            }
            let last = i32::try_from(buttons.len()).unwrap_or(1) - 1;
            let ix = usize::try_from(ix.min(last)).unwrap_or(0);
            i32::from(buttons[ix].points)
        };
        let next = u8::try_from(next.clamp(0, 100)).unwrap_or(0);
        (next > 0).then_some(next)
    }

    /// The buttons of the control for `points`: −, the value and + have
    /// their own drawing, so the stepped formats have none here.
    #[must_use]
    pub fn buttons(self, points: Option<u8>) -> Vec<ScoreButton> {
        let p = points.filter(|p| *p > 0);
        match self {
            Self::Point100 | Self::Point10Decimal => Vec::new(),
            Self::Point10 => (1..=10)
                .map(|n| ScoreButton {
                    label: ScoreLabel::Number(n.to_string()),
                    points: n * 10,
                    on: p.is_some_and(|p| round_div(p, 10).max(1) == n),
                })
                .collect(),
            Self::Point5 => {
                let lit = p.map_or(0, |p| self.stars(p));
                (1..=5)
                    .map(|n| ScoreButton {
                        label: ScoreLabel::Star(n <= lit),
                        points: n * 20,
                        on: n <= lit,
                    })
                    .collect()
            }
            Self::Point3 => Face::ALL
                .iter()
                .map(|f| ScoreButton {
                    label: ScoreLabel::Face(*f),
                    points: f.points(),
                    on: p.is_some_and(|p| Face::of(p) == *f),
                })
                .collect(),
        }
    }

    /// The points a key picks, if it picks one: the digits of the
    /// one-click formats (1–9 and 0 for 10 on the ten-point scale, 1–5
    /// stars, 1–3 faces).
    #[must_use]
    pub fn key_points(self, key: &str) -> Option<u8> {
        let digit: u8 = key.parse().ok().filter(|d: &u8| *d <= 9)?;
        match self {
            Self::Point10 => Some(if digit == 0 { 100 } else { digit * 10 }),
            Self::Point5 if (1..=5).contains(&digit) => Some(digit * 20),
            Self::Point3 if (1..=3).contains(&digit) => {
                Some(Face::ALL[usize::from(digit - 1)].points())
            }
            _ => None,
        }
    }

    /// A typed score in this format as points: "85" on the 100-point
    /// scale; "8.5" or "8,5" on ten, rounded to the nearest 0.5. `None`
    /// when it is not a score of the format; `Some(None)` for an empty
    /// field, which clears it.
    #[must_use]
    pub fn parse(self, typed: &str) -> Option<Option<u8>> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Some(None);
        }
        let value: f64 = typed.replace(',', ".").parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        let points = match self {
            Self::Point100 if value <= 100.0 && value.fract() == 0.0 => value,
            Self::Point10Decimal if value <= 10.0 => (value * 2.0).round() * 5.0,
            _ => return None,
        };
        // In range by the checks above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let points = points as u8;
        Some((points > 0).then_some(points))
    }

    /// The value as its field shows it for typing: "85", "8.5", or empty.
    #[must_use]
    pub fn field_text(self, points: Option<u8>) -> String {
        match self {
            Self::Point100 | Self::Point10Decimal => self.text(points).unwrap_or_default(),
            _ => String::new(),
        }
    }
}

/// The statuses the status menu offers, in its order (the design's).
pub const STATUSES: [ListStatus; 6] = [
    ListStatus::Current,
    ListStatus::Planning,
    ListStatus::Completed,
    ListStatus::Repeating,
    ListStatus::Paused,
    ListStatus::Dropped,
];

/// How much of a work there is, to hold progress to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    /// Episodes or chapters, when known.
    pub count: Option<u32>,
    /// Volumes, when known (manga).
    pub volumes: Option<u32>,
}

/// The editor's copy of an entry: every field it edits, changed in place
/// until Save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Where it sits in the list.
    pub status: ListStatus,
    /// Episodes or chapters.
    pub progress: u32,
    /// Volumes (manga).
    pub volumes: u32,
    /// Rewatches or rereads.
    pub repeat: u32,
    /// 1–100 points, or none.
    pub score: Option<u8>,
    /// When the user started.
    pub started: Option<PartialDate>,
    /// When the user finished.
    pub completed: Option<PartialDate>,
    /// The notes; empty is none.
    pub notes: String,
    /// The custom lists it is in, by name.
    pub lists: Vec<String>,
    /// Shown only in its custom lists.
    pub hidden: bool,
    /// Hidden from other users.
    pub private: bool,
}

/// A date with a year in it, else none: a date without its year says
/// nothing to keep.
fn known(d: Option<PartialDate>) -> Option<PartialDate> {
    d.filter(|d| d.year.is_some())
}

impl Draft {
    /// The draft of `entry`.
    #[must_use]
    pub fn of(entry: &ListEntry) -> Self {
        Self {
            status: entry.status,
            progress: entry.progress.count,
            volumes: entry.progress.volumes,
            repeat: entry.details.repeat,
            score: entry.score.map(tracker::Score::points),
            started: known(entry.details.started),
            completed: known(entry.details.completed),
            notes: entry.details.notes.clone().unwrap_or_default(),
            lists: entry.custom_lists.clone(),
            hidden: entry.hidden_from_status_lists,
            private: entry.details.private,
        }
    }

    /// `entry` with the draft's fields in it; everything the draft does
    /// not edit stays as it was.
    #[must_use]
    pub fn apply_to(&self, entry: &ListEntry) -> ListEntry {
        let mut out = entry.clone();
        out.status = self.status;
        out.progress.count = self.progress;
        out.progress.volumes = self.volumes;
        out.score = self.score.and_then(tracker::Score::new);
        out.custom_lists.clone_from(&self.lists);
        out.hidden_from_status_lists = self.hidden;
        out.details = EntryDetails {
            notes: (!self.notes.trim().is_empty()).then(|| self.notes.clone()),
            started: self.started,
            completed: self.completed,
            repeat: self.repeat,
            private: self.private,
            ..entry.details.clone()
        };
        out
    }

    /// Sets the status, filling the dates it implies when they are
    /// empty: Completed the finish date, Watching or Reading the start
    /// date. Completed also fills progress to the end when the end is
    /// known.
    pub fn set_status(&mut self, status: ListStatus, totals: Totals, today: PartialDate) {
        self.status = status;
        match status {
            ListStatus::Completed => {
                if self.completed.is_none() {
                    self.completed = Some(today);
                }
                if let Some(total) = totals.count {
                    self.progress = self.progress.max(total);
                }
                if let Some(total) = totals.volumes {
                    self.volumes = self.volumes.max(total);
                }
            }
            ListStatus::Current | ListStatus::Repeating if self.started.is_none() => {
                self.started = Some(today);
            }
            _ => {}
        }
    }

    /// Sets the progress, held to the work's end: the first on a planned
    /// work makes it Watching or Reading; the last makes it Completed.
    pub fn set_progress(&mut self, progress: u32, totals: Totals, today: PartialDate) {
        let progress = totals.count.map_or(progress, |t| progress.min(t));
        let was = self.progress;
        self.progress = progress;
        if was == 0 && progress > 0 && self.status == ListStatus::Planning {
            self.set_status(ListStatus::Current, totals, today);
        }
        let ended = totals.count.is_some_and(|t| t > 0 && progress == t);
        if ended && progress > was && self.status != ListStatus::Completed {
            self.set_status(ListStatus::Completed, totals, today);
        }
    }

    /// Sets the volumes, held to the work's.
    pub fn set_volumes(&mut self, volumes: u32, totals: Totals) {
        self.volumes = totals.volumes.map_or(volumes, |t| volumes.min(t));
    }

    /// Ticks or unticks `list`, keeping the order of `available`.
    pub fn toggle_list(&mut self, list: &str, available: &[String]) {
        if let Some(ix) = self.lists.iter().position(|l| l == list) {
            self.lists.remove(ix);
            return;
        }
        self.lists.push(list.to_owned());
        let place = |l: &String| available.iter().position(|a| a == l).unwrap_or(usize::MAX);
        self.lists.sort_by_key(place);
    }
}

/// `d` as its field shows it for typing: "2026-10-04", "2026-10",
/// "2026", or empty.
#[must_use]
pub fn date_text(d: Option<PartialDate>) -> String {
    let Some(d) = d else {
        return String::new();
    };
    let Some(y) = d.year else {
        return String::new();
    };
    match (d.month, d.day) {
        (Some(m), Some(day)) => format!("{y:04}-{m:02}-{day:02}"),
        (Some(m), None) => format!("{y:04}-{m:02}"),
        _ => format!("{y:04}"),
    }
}

/// A typed date: "2026-10-04", "2026-10" or "2026", with `-`, `/` or
/// `.` between the parts. `Some(None)` for an empty field, which clears
/// the date; `None` for anything that is not a real date.
#[must_use]
pub fn parse_date(typed: &str) -> Option<Option<PartialDate>> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Some(None);
    }
    let parts: Vec<&str> = typed.split(['-', '/', '.']).collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let year: u16 = parts[0]
        .parse()
        .ok()
        .filter(|y| (1900..=2999).contains(y))?;
    if parts[0].len() != 4 {
        return None;
    }
    let month: Option<u8> = match parts.get(1) {
        Some(m) => Some(m.parse().ok().filter(|m| (1..=12).contains(m))?),
        None => None,
    };
    let day: Option<u8> = match parts.get(2) {
        Some(d) => {
            let d: u8 = d.parse().ok()?;
            let m = month?;
            jiff::civil::Date::new(
                i16::try_from(year).ok()?,
                i8::try_from(m).ok()?,
                i8::try_from(d).ok()?,
            )
            .ok()?;
            Some(d)
        }
        None => None,
    };
    Some(Some(PartialDate {
        year: Some(year),
        month,
        day,
    }))
}

/// Today's local date as the tracker holds dates.
#[must_use]
pub fn today() -> PartialDate {
    let now = jiff::Timestamp::try_from(std::time::SystemTime::now())
        .ok()
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).date());
    now.map_or_else(PartialDate::default, |d| PartialDate {
        year: u16::try_from(d.year()).ok(),
        month: u8::try_from(d.month()).ok(),
        day: u8::try_from(d.day()).ok(),
    })
}

/// How the "In lists" line lays out: the lead label, the chips, then a
/// "+N" chip for those left out, then the add button and the pills,
/// wrapping as a flex row does.
#[derive(Debug, Clone, PartialEq)]
pub struct ChipRow {
    /// The width of the line.
    pub width: f32,
    /// The space between items, both ways.
    pub gap: f32,
    /// The lead label's width.
    pub lead: f32,
    /// The widths of what comes after the chips: the add button and the
    /// pills.
    pub tail: Vec<f32>,
    /// The most lines it may take.
    pub max_lines: usize,
}

impl ChipRow {
    /// The lines `items` take, each item no wider than the line.
    fn lines(&self, items: impl IntoIterator<Item = f32>) -> usize {
        let mut lines = 0;
        let mut x = 0.0_f32;
        for w in items {
            let w = w.min(self.width);
            if lines == 0 || x + self.gap + w > self.width + 0.5 {
                lines += 1;
                x = w;
            } else {
                x += self.gap + w;
            }
        }
        lines
    }

    /// How many of the chips `widths` to show, the rest folded into one
    /// "+N" chip `more(n)` wide, so the line takes at most
    /// [`ChipRow::max_lines`] lines. All of them when they fit.
    #[must_use]
    pub fn fit(&self, widths: &[f32], more: impl Fn(usize) -> f32) -> usize {
        let fits = |shown: usize| {
            let hidden = widths.len() - shown;
            let items = std::iter::once(self.lead)
                .chain(widths[..shown].iter().copied())
                .chain((hidden > 0).then(|| more(hidden)))
                .chain(self.tail.iter().copied());
            self.lines(items) <= self.max_lines
        };
        (0..=widths.len()).rev().find(|n| fits(*n)).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_POINTS: std::ops::RangeInclusive<u8> = 1..=100;

    #[test]
    fn one_score_shows_in_each_format_as_the_design_does() {
        let s = Some(85);
        assert_eq!(ScoreFormat::Point100.text(s).as_deref(), Some("85"));
        assert_eq!(ScoreFormat::Point10Decimal.text(s).as_deref(), Some("8.5"));
        assert_eq!(ScoreFormat::Point10.text(s).as_deref(), Some("9"));
        assert_eq!(ScoreFormat::Point5.text(s).as_deref(), Some("★★★★☆"));
        assert_eq!(ScoreFormat::Point3.text(s), None);
        assert_eq!(Face::of(85), Face::Liked);
        assert_eq!(Face::of(50), Face::Neutral);
        assert_eq!(Face::of(20), Face::Disliked);
        for f in ScoreFormat::ALL {
            assert_eq!(f.text(None), None, "{f:?}");
        }
        assert_eq!(
            ScoreFormat::Point10Decimal.text(Some(80)).as_deref(),
            Some("8.0")
        );
        assert_eq!(
            ScoreFormat::Point10Decimal.text(Some(83)).as_deref(),
            Some("8.5")
        );
        assert_eq!(
            ScoreFormat::Point10Decimal.text(Some(82)).as_deref(),
            Some("8.0")
        );
        // The lowest scores still show one of the scale.
        assert_eq!(ScoreFormat::Point10.text(Some(1)).as_deref(), Some("1"));
        assert_eq!(ScoreFormat::Point5.text(Some(1)).as_deref(), Some("★☆☆☆☆"));
    }

    #[test]
    fn the_header_suffix_and_star_follow_the_format() {
        assert_eq!(ScoreFormat::Point100.out_of(), Some("/ 100"));
        assert_eq!(ScoreFormat::Point10.out_of(), Some("/ 10"));
        assert_eq!(ScoreFormat::Point5.out_of(), None);
        assert!(ScoreFormat::Point10Decimal.starred());
        assert!(!ScoreFormat::Point5.starred() && !ScoreFormat::Point3.starred());
    }

    #[test]
    fn exactly_one_button_or_a_run_of_stars_is_lit_for_every_score() {
        for p in ALL_POINTS {
            let ten = ScoreFormat::Point10.buttons(Some(p));
            assert_eq!(ten.iter().filter(|b| b.on).count(), 1, "{p}");
            let faces = ScoreFormat::Point3.buttons(Some(p));
            assert_eq!(faces.iter().filter(|b| b.on).count(), 1, "{p}");
            let stars = ScoreFormat::Point5.buttons(Some(p));
            let lit = stars.iter().take_while(|b| b.on).count();
            assert!(
                lit >= 1 && stars.iter().filter(|b| b.on).count() == lit,
                "{p}"
            );
        }
        for f in [
            ScoreFormat::Point10,
            ScoreFormat::Point5,
            ScoreFormat::Point3,
        ] {
            assert!(f.buttons(None).iter().all(|b| !b.on), "{f:?}");
        }
    }

    #[test]
    fn a_picked_button_shows_as_itself() {
        for f in [
            ScoreFormat::Point10,
            ScoreFormat::Point5,
            ScoreFormat::Point3,
        ] {
            for b in f.buttons(None) {
                let shown = f.buttons(Some(b.points));
                let lit = shown.iter().rposition(|x| x.on).unwrap();
                assert_eq!(shown[lit].points, b.points, "{f:?}");
            }
        }
    }

    #[test]
    fn steps_are_one_point_or_half_a_point_and_stop_at_the_ends() {
        let f = ScoreFormat::Point10Decimal;
        assert_eq!(f.stepped_by(Some(85), 1), Some(90));
        assert_eq!(f.stepped_by(Some(85), -1), Some(80));
        // Off the grid, back on it first.
        assert_eq!(f.stepped_by(Some(83), 1), Some(90));
        assert_eq!(f.stepped_by(Some(100), 1), Some(100));
        assert_eq!(f.stepped_by(Some(5), -1), None);
        assert_eq!(f.stepped_by(None, 1), Some(5));
        assert_eq!(f.stepped_by(None, -1), None);
        let h = ScoreFormat::Point100;
        assert_eq!(h.stepped_by(Some(85), 1), Some(86));
        assert_eq!(h.stepped_by(Some(85), 10), Some(95));
        assert_eq!(h.stepped_by(Some(95), 10), Some(100));
        assert_eq!(h.stepped_by(Some(5), -10), None);
        // The one-click formats move one button.
        let s = ScoreFormat::Point5;
        assert_eq!(s.stepped_by(Some(60), 1), Some(80));
        assert_eq!(s.stepped_by(Some(100), 1), Some(100));
        assert_eq!(s.stepped_by(None, 1), Some(20));
        assert_eq!(ScoreFormat::Point3.stepped_by(Some(50), -1), Some(20));
        assert_eq!(ScoreFormat::Point10.stepped_by(Some(90), 1), Some(100));
    }

    #[test]
    fn the_digit_keys_pick_in_the_one_click_formats() {
        assert_eq!(ScoreFormat::Point10.key_points("7"), Some(70));
        assert_eq!(ScoreFormat::Point10.key_points("0"), Some(100));
        assert_eq!(ScoreFormat::Point5.key_points("4"), Some(80));
        assert_eq!(ScoreFormat::Point5.key_points("6"), None);
        assert_eq!(ScoreFormat::Point3.key_points("3"), Some(85));
        assert_eq!(ScoreFormat::Point3.key_points("4"), None);
        assert_eq!(ScoreFormat::Point100.key_points("5"), None);
        assert_eq!(ScoreFormat::Point10.key_points("a"), None);
    }

    #[test]
    fn typed_scores_round_to_the_format() {
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(d.parse("8.5"), Some(Some(85)));
        assert_eq!(d.parse("8,5"), Some(Some(85)));
        assert_eq!(d.parse("8.3"), Some(Some(85)));
        assert_eq!(d.parse("8.2"), Some(Some(80)));
        assert_eq!(d.parse("10"), Some(Some(100)));
        assert_eq!(d.parse("10.5"), None);
        assert_eq!(d.parse("0"), Some(None));
        assert_eq!(d.parse(""), Some(None));
        assert_eq!(d.parse("abc"), None);
        assert_eq!(d.parse("-1"), None);
        let h = ScoreFormat::Point100;
        assert_eq!(h.parse("85"), Some(Some(85)));
        assert_eq!(h.parse("85.5"), None);
        assert_eq!(h.parse("101"), None);
        assert_eq!(ScoreFormat::Point5.parse("3"), None);
        // What the field shows reads back as the same score.
        for p in ALL_POINTS {
            for f in [ScoreFormat::Point100, ScoreFormat::Point10Decimal] {
                let shown = f.field_text(Some(p));
                let back = f.parse(&shown).unwrap();
                assert_eq!(f.text(back), f.text(Some(p)), "{f:?} {p}");
            }
        }
    }

    fn entry() -> ListEntry {
        let mut e = tracker::fake::entry(
            tracker::MediaKind::Anime,
            1,
            "Lantern Road",
            ListStatus::Current,
            7,
        );
        e.score = tracker::Score::new(85);
        e.custom_lists = vec!["Comfort shows".into()];
        e.details.notes = Some("Skip the recap.".into());
        e.details.started = Some(day(2026, 10, 4));
        e
    }

    fn day(y: u16, m: u8, d: u8) -> PartialDate {
        PartialDate {
            year: Some(y),
            month: Some(m),
            day: Some(d),
        }
    }

    #[test]
    fn a_draft_round_trips_its_entry() {
        let e = entry();
        let d = Draft::of(&e);
        assert_eq!(d.apply_to(&e), e);
    }

    #[test]
    fn completed_fills_the_finish_date_and_the_end_once() {
        let mut d = Draft::of(&entry());
        d.completed = None;
        let totals = Totals {
            count: Some(24),
            volumes: None,
        };
        d.set_status(ListStatus::Completed, totals, day(2026, 12, 18));
        assert_eq!(d.completed, Some(day(2026, 12, 18)));
        assert_eq!(d.progress, 24);
        // Set already: kept.
        d.set_status(ListStatus::Completed, totals, day(2027, 1, 1));
        assert_eq!(d.completed, Some(day(2026, 12, 18)));
    }

    #[test]
    fn progress_moves_the_status_as_the_rules_say() {
        let totals = Totals {
            count: Some(3),
            volumes: None,
        };
        let mut d = Draft::of(&entry());
        d.status = ListStatus::Planning;
        d.progress = 0;
        d.started = None;
        d.completed = None;
        d.set_progress(1, totals, day(2026, 12, 18));
        assert_eq!(d.status, ListStatus::Current);
        assert_eq!(d.started, Some(day(2026, 12, 18)));
        d.set_progress(9, totals, day(2026, 12, 19));
        assert_eq!(d.progress, 3, "held to the end");
        assert_eq!(d.status, ListStatus::Completed);
        assert_eq!(d.completed, Some(day(2026, 12, 19)));
        // Going back does not undo the status.
        d.set_progress(2, totals, day(2026, 12, 20));
        assert_eq!(d.status, ListStatus::Completed);
        // No known end: no limit and no Completed.
        let mut open = Draft::of(&entry());
        open.status = ListStatus::Current;
        open.set_progress(500, Totals::default(), day(2026, 12, 18));
        assert_eq!((open.progress, open.status), (500, ListStatus::Current));
    }

    #[test]
    fn ticked_lists_keep_the_accounts_order() {
        let available: Vec<String> = ["A", "B", "C"].map(String::from).to_vec();
        let mut d = Draft::of(&entry());
        d.lists = vec!["C".into()];
        d.toggle_list("A", &available);
        assert_eq!(d.lists, ["A", "C"]);
        d.toggle_list("C", &available);
        assert_eq!(d.lists, ["A"]);
    }

    #[test]
    fn dates_read_as_typed_and_show_as_they_read() {
        assert_eq!(parse_date("2026-10-04"), Some(Some(day(2026, 10, 4))));
        assert_eq!(parse_date("2026/10/04"), Some(Some(day(2026, 10, 4))));
        assert_eq!(
            parse_date("2026-10"),
            Some(Some(PartialDate {
                year: Some(2026),
                month: Some(10),
                day: None
            }))
        );
        assert_eq!(parse_date(" "), Some(None));
        assert_eq!(parse_date("2026-02-30"), None);
        assert_eq!(parse_date("2026-13"), None);
        assert_eq!(parse_date("26-10-04"), None);
        assert_eq!(parse_date("2026--04"), None);
        assert_eq!(parse_date("soon"), None);
        for t in ["2026-10-04", "2026-10", "2026", ""] {
            assert_eq!(date_text(parse_date(t).unwrap()), t);
        }
        let t = today();
        assert!(t.year.is_some() && t.month.is_some() && t.day.is_some());
    }

    #[test]
    fn chips_fill_two_lines_then_fold_into_plus_n() {
        let row = ChipRow {
            width: 300.0,
            gap: 8.0,
            lead: 50.0,
            tail: vec![100.0],
            max_lines: 2,
        };
        // Everything fits on one line.
        assert_eq!(row.fit(&[60.0, 60.0], |_| 40.0), 2);
        // Thirty chips of 80: line one holds the lead and three chips
        // (50 + 3 × 88 = 314 > 300, so two), line two three chips, the
        // +N and the add button must share what is left.
        let many = vec![80.0; 30];
        let shown = row.fit(&many, |_| 40.0);
        assert!(shown < 30);
        let hidden = 30 - shown;
        let items = std::iter::once(50.0)
            .chain(many[..shown].iter().copied())
            .chain([40.0, 100.0]);
        assert!(row.lines(items) <= 2, "{shown} shown, {hidden} folded");
        // One more would not fit.
        let items = std::iter::once(50.0)
            .chain(many[..=shown].iter().copied())
            .chain([40.0, 100.0]);
        assert!(row.lines(items) > 2);
        // A chip wider than the line takes a line of its own, cut short.
        let bare = ChipRow {
            tail: Vec::new(),
            ..row.clone()
        };
        assert_eq!(bare.fit(&[900.0], |_| 40.0), 1);
        // With the add button too it would take three lines: folded.
        assert_eq!(row.fit(&[900.0], |_| 40.0), 0);
        assert_eq!(row.fit(&[], |_| 40.0), 0);
    }
}
