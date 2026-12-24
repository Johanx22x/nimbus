// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the entry controls show and do, without drawing anything: the
//! score in each of the account's five formats, edits laid on the
//! dialog's copy with their side effects, the changes Save sends, dates
//! as typed, and how many "In lists" chips fit on two lines.
//!
//! Scores are the domain's [`FormatScore`]: exactly what the user picks
//! in the account's own format, which is what the tracker is sent.

use domain::entry::{EntryChange, EntryValues, FuzzyDate, WorkFacts, with_side_effects};
pub use domain::entry::{FormatScore, ScoreFormat, Smiley};
use tracker::ListStatus;

/// The message id of a face's name.
#[must_use]
pub const fn face_label(face: Smiley) -> &'static str {
    match face {
        Smiley::Disliked => "entry-score-disliked",
        Smiley::Neutral => "entry-score-neutral",
        Smiley::Liked => "entry-score-liked",
    }
}

/// The faces, lowest first.
pub const FACES: [Smiley; 3] = [Smiley::Disliked, Smiley::Neutral, Smiley::Liked];

/// A button of the score control: what it shows and the score a click
/// on it sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoreButton {
    /// What it shows.
    pub label: ScoreLabel,
    /// The score it sets.
    pub score: FormatScore,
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
    Face(Smiley),
}

/// `score` in `format`, whatever format it came in.
fn shown_in(format: ScoreFormat, score: Option<FormatScore>) -> Option<FormatScore> {
    score.and_then(|s| s.in_format(format))
}

/// Whole units of `score`: 8 of 10, 4 stars, 2 (neutral).
fn units(score: FormatScore) -> u16 {
    score.tenths() / 10
}

/// The score as the header shows it: "85", "8.5", "9", "★★★★☆", or
/// `None` for a face (drawn with its name) and for no score.
#[must_use]
pub fn score_text(format: ScoreFormat, score: Option<FormatScore>) -> Option<String> {
    let s = shown_in(format, score)?;
    Some(match format {
        ScoreFormat::Point5 => {
            let n = usize::from(units(s).min(5));
            format!("{}{}", "★".repeat(n), "☆".repeat(5 - n))
        }
        ScoreFormat::Point3 => return None,
        _ => s.to_string(),
    })
}

/// What follows the value in the header: "/ 100", "/ 10", or nothing.
#[must_use]
pub const fn out_of(format: ScoreFormat) -> Option<&'static str> {
    match format {
        ScoreFormat::Point100 => Some("/ 100"),
        ScoreFormat::Point10Decimal | ScoreFormat::Point10 => Some("/ 10"),
        ScoreFormat::Point5 | ScoreFormat::Point3 => None,
    }
}

/// Whether the header puts a star before the value: the number formats
/// do; stars and faces show themselves.
#[must_use]
pub const fn starred(format: ScoreFormat) -> bool {
    matches!(
        format,
        ScoreFormat::Point100 | ScoreFormat::Point10Decimal | ScoreFormat::Point10
    )
}

/// Whether the control is −, the value, + and a slider; else a row of
/// buttons picked with one click.
#[must_use]
pub const fn stepped(format: ScoreFormat) -> bool {
    matches!(format, ScoreFormat::Point100 | ScoreFormat::Point10Decimal)
}

/// The buttons of a one-click format; none for the stepped ones.
#[must_use]
pub fn buttons(format: ScoreFormat, score: Option<FormatScore>) -> Vec<ScoreButton> {
    let now = shown_in(format, score).map_or(0, units);
    let make = |n: u16, label: ScoreLabel, on: bool| {
        FormatScore::units(format, n).map(|score| ScoreButton { label, score, on })
    };
    match format {
        ScoreFormat::Point100 | ScoreFormat::Point10Decimal => Vec::new(),
        ScoreFormat::Point10 => (1..=10)
            .filter_map(|n| make(n, ScoreLabel::Number(n.to_string()), n == now))
            .collect(),
        ScoreFormat::Point5 => (1..=5)
            .filter_map(|n| make(n, ScoreLabel::Star(n <= now), n <= now))
            .collect(),
        ScoreFormat::Point3 => FACES
            .iter()
            .zip(1..)
            .filter_map(|(f, n)| make(n, ScoreLabel::Face(*f), n == now))
            .collect(),
    }
}

/// `score` moved `steps` steps (negative is down): 1 or 0.5 a step on the
/// stepped formats, one button on the others. Below the lowest is no
/// score; above the highest stays there.
#[must_use]
pub fn step_score(
    format: ScoreFormat,
    score: Option<FormatScore>,
    steps: i32,
) -> Option<FormatScore> {
    let mut s = shown_in(format, score);
    if stepped(format) {
        for _ in 0..steps.unsigned_abs() {
            s = FormatScore::stepped(s, format, steps > 0);
        }
        return s;
    }
    let now = i32::from(s.map_or(0, units));
    let max = i32::from(format.max_tenths() / 10);
    let next = (now + steps).clamp(0, max);
    u16::try_from(next)
        .ok()
        .and_then(|n| FormatScore::units(format, n))
}

/// The score a key picks in a one-click format: 1–9 and 0 for 10 on the
/// ten-point scale, 1–5 stars, 1–3 faces.
#[must_use]
pub fn key_score(format: ScoreFormat, key: &str) -> Option<FormatScore> {
    let digit: u16 = key.parse().ok().filter(|d: &u16| *d <= 9)?;
    match format {
        ScoreFormat::Point10 => FormatScore::units(format, if digit == 0 { 10 } else { digit }),
        ScoreFormat::Point5 | ScoreFormat::Point3 => FormatScore::units(format, digit),
        _ => None,
    }
}

/// A typed score: `Some(None)` for an empty field or 0, which clears it;
/// `None` for text that is not a score of the format.
#[must_use]
pub fn parse_score(format: ScoreFormat, typed: &str) -> Option<Option<FormatScore>> {
    format.parse(typed).ok()
}

/// The value as its field shows it for typing: "85", "8.5", or empty.
#[must_use]
pub fn field_text(format: ScoreFormat, score: Option<FormatScore>) -> String {
    if stepped(format) {
        shown_in(format, score).map_or_else(String::new, |s| s.to_string())
    } else {
        String::new()
    }
}

/// How far along its scale `score` is, 0 to 1, for the slider.
#[must_use]
pub fn fraction(format: ScoreFormat, score: Option<FormatScore>) -> f32 {
    let t = shown_in(format, score).map_or(0, FormatScore::tenths);
    f32::from(t) / f32::from(format.max_tenths())
}

/// The score at `fraction` of the scale, on the stepper's grid.
#[must_use]
pub fn at_fraction(format: ScoreFormat, fraction: f32) -> Option<FormatScore> {
    let step = f32::from(format.step_tenths());
    let f = fraction.clamp(0.0, 1.0);
    // In range: the fraction is clamped to 0..=1.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let tenths = ((f * f32::from(format.max_tenths()) / step).round() * step) as u16;
    FormatScore::new(format, tenths)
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

/// The tracker's status for the domain's, for labels and colours.
#[must_use]
pub fn shown_status(s: domain::tracker::ListStatus) -> ListStatus {
    crate::services::convert::to_remote_status(s)
}

/// Lays `change` on `values` with the side effects the services add to
/// it, so the dialog shows what Save will leave.
pub fn edit(values: &mut EntryValues, change: &EntryChange, facts: WorkFacts, today: FuzzyDate) {
    for c in with_side_effects(change, values, facts, today) {
        values.apply(&c);
    }
}

/// The changes that make `before` into `after`, one per field, in the
/// order they are best sent: the status first, as the rest may follow it.
#[must_use]
pub fn changes(before: &EntryValues, after: &EntryValues) -> Vec<EntryChange> {
    let mut out = Vec::new();
    if let Some(s) = after.status.filter(|s| before.status != Some(*s)) {
        out.push(EntryChange::Status(s));
    }
    if before.progress != after.progress {
        out.push(EntryChange::Progress(after.progress));
    }
    if before.volumes != after.volumes {
        out.push(EntryChange::Volumes(after.volumes));
    }
    if before.score != after.score {
        out.push(EntryChange::Score(after.score));
    }
    if before.started != after.started {
        out.push(EntryChange::Started(after.started));
    }
    if before.completed != after.completed {
        out.push(EntryChange::Completed(after.completed));
    }
    if before.repeat != after.repeat {
        out.push(EntryChange::Repeat(after.repeat));
    }
    if before.notes != after.notes {
        out.push(EntryChange::Notes(after.notes.clone()));
    }
    if before.private != after.private {
        out.push(EntryChange::Private(after.private));
    }
    if before.hidden != after.hidden {
        out.push(EntryChange::Hidden(after.hidden));
    }
    for name in after.lists.difference(&before.lists) {
        out.push(EntryChange::List {
            name: name.clone(),
            member: true,
        });
    }
    for name in before.lists.difference(&after.lists) {
        out.push(EntryChange::List {
            name: name.clone(),
            member: false,
        });
    }
    out
}

/// The entry Save leaves: `fresh`, the entry as it is now, with every
/// field the dialog changed from `base`, the entry it opened on, set as
/// the dialog has it. A field left alone keeps what came in meanwhile;
/// lists go one by one.
#[must_use]
pub fn target(fresh: &EntryValues, base: &EntryValues, draft: &EntryValues) -> EntryValues {
    fn pick<T: PartialEq + Clone>(fresh: &T, base: &T, draft: &T) -> T {
        if draft == base { fresh } else { draft }.clone()
    }
    let mut out = EntryValues {
        status: pick(&fresh.status, &base.status, &draft.status),
        progress: pick(&fresh.progress, &base.progress, &draft.progress),
        volumes: pick(&fresh.volumes, &base.volumes, &draft.volumes),
        score: pick(&fresh.score, &base.score, &draft.score),
        started: pick(&fresh.started, &base.started, &draft.started),
        completed: pick(&fresh.completed, &base.completed, &draft.completed),
        repeat: pick(&fresh.repeat, &base.repeat, &draft.repeat),
        notes: pick(&fresh.notes, &base.notes, &draft.notes),
        private: pick(&fresh.private, &base.private, &draft.private),
        hidden: pick(&fresh.hidden, &base.hidden, &draft.hidden),
        lists: fresh.lists.clone(),
    };
    for name in draft.lists.difference(&base.lists) {
        out.lists.insert(name.clone());
    }
    for name in base.lists.difference(&draft.lists) {
        out.lists.remove(name);
    }
    out
}

/// The most changes a plan holds: every field twice over, and then some.
const PLAN_MAX: usize = 48;

/// The changes that leave `now` exactly as `target`, when each one also
/// brings the side effects the services add: a change whose side effect
/// moves a field already right is followed by one that sets it back. So
/// "Planning, one more, back to Planning" stays Planning, and a finish
/// date cleared after "Completed" stays clear.
#[must_use]
pub fn plan(
    now: &EntryValues,
    target: &EntryValues,
    facts: WorkFacts,
    today: FuzzyDate,
) -> Vec<EntryChange> {
    let mut sim = now.clone();
    let mut out = Vec::new();
    while out.len() < PLAN_MAX {
        let Some(change) = changes(&sim, target).into_iter().next() else {
            break;
        };
        edit(&mut sim, &change, facts, today);
        out.push(change);
    }
    out
}

/// `d` as its field shows it for typing: "2026-10-04", "2026-10",
/// "2026", or empty.
#[must_use]
pub fn date_text(d: Option<FuzzyDate>) -> String {
    d.map_or_else(String::new, |d| d.to_string())
}

/// A typed date: "2026-10-04", "2026-10" or "2026", with `-`, `/` or
/// `.` between the parts. `Some(None)` for an empty field, which clears
/// the date; `None` for anything that is not a real date.
#[must_use]
pub fn parse_date(typed: &str) -> Option<Option<FuzzyDate>> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Some(None);
    }
    // A date the tracker holds without a year reads back as shown.
    if typed.starts_with("--") {
        return typed.parse::<FuzzyDate>().ok().map(Some);
    }
    let parts: Vec<&str> = typed.split(['-', '/', '.']).collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty()) || parts[0].len() != 4 {
        return None;
    }
    let year: u16 = parts[0]
        .parse()
        .ok()
        .filter(|y| (1900..=2999).contains(y))?;
    let month: Option<u8> = match parts.get(1) {
        Some(m) => Some(m.parse().ok()?),
        None => None,
    };
    let day: Option<u8> = match parts.get(2) {
        Some(d) => Some(d.parse().ok()?),
        None => None,
    };
    FuzzyDate::new(year, month, day).ok().map(Some)
}

/// Today's local date.
#[must_use]
pub fn today() -> Option<FuzzyDate> {
    let t = jiff::Timestamp::try_from(std::time::SystemTime::now()).ok()?;
    let d = t.to_zoned(jiff::tz::TimeZone::system()).date();
    FuzzyDate::ymd(
        u16::try_from(d.year()).ok()?,
        u8::try_from(d.month()).ok()?,
        u8::try_from(d.day()).ok()?,
    )
    .ok()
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
    use domain::tracker::ListStatus as Dom;

    use super::*;

    fn s(format: ScoreFormat, tenths: u16) -> Option<FormatScore> {
        FormatScore::new(format, tenths)
    }

    #[test]
    fn one_score_shows_in_each_format_as_the_design_does() {
        use ScoreFormat::{Point3, Point5, Point10, Point10Decimal, Point100};
        assert_eq!(
            score_text(Point100, s(Point100, 850)).as_deref(),
            Some("85")
        );
        assert_eq!(
            score_text(Point10Decimal, s(Point10Decimal, 85)).as_deref(),
            Some("8.5")
        );
        assert_eq!(score_text(Point10, s(Point10, 90)).as_deref(), Some("9"));
        assert_eq!(score_text(Point5, s(Point5, 40)).as_deref(), Some("★★★★☆"));
        assert_eq!(score_text(Point3, s(Point3, 30)), None);
        for f in ScoreFormat::ALL {
            assert_eq!(score_text(f, None), None, "{f:?}");
        }
        // A score kept in another format shows in the account's.
        assert_eq!(
            score_text(Point10Decimal, s(Point100, 850)).as_deref(),
            Some("8.5")
        );
        assert_eq!(out_of(Point100), Some("/ 100"));
        assert_eq!(out_of(Point10), Some("/ 10"));
        assert_eq!(out_of(Point5), None);
        assert!(starred(Point10Decimal) && !starred(Point5) && !starred(Point3));
    }

    #[test]
    fn exactly_the_picked_button_or_a_run_of_stars_is_lit() {
        for n in 1..=10 {
            let b = buttons(ScoreFormat::Point10, s(ScoreFormat::Point10, n * 10));
            assert_eq!(b.len(), 10);
            let lit: Vec<usize> = (0..10).filter(|i| b[*i].on).collect();
            assert_eq!(lit, [usize::from(n - 1)]);
        }
        let stars = buttons(ScoreFormat::Point5, s(ScoreFormat::Point5, 30));
        assert_eq!(
            stars.iter().map(|b| b.on).collect::<Vec<_>>(),
            [true, true, true, false, false]
        );
        let faces = buttons(ScoreFormat::Point3, s(ScoreFormat::Point3, 20));
        assert_eq!(faces.iter().filter(|b| b.on).count(), 1);
        assert!(faces[1].on);
        for f in [
            ScoreFormat::Point10,
            ScoreFormat::Point5,
            ScoreFormat::Point3,
        ] {
            assert!(buttons(f, None).iter().all(|b| !b.on), "{f:?}");
            for b in buttons(f, None) {
                let shown = buttons(f, Some(b.score));
                let last = shown.iter().rposition(|x| x.on).unwrap();
                assert_eq!(shown[last].score, b.score, "{f:?}");
            }
        }
        assert_eq!(buttons(ScoreFormat::Point100, None), []);
    }

    #[test]
    fn steps_are_one_or_half_a_point_and_stop_at_the_ends() {
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(step_score(d, s(d, 85), 1), s(d, 90));
        assert_eq!(step_score(d, s(d, 85), -1), s(d, 80));
        assert_eq!(step_score(d, s(d, 100), 1), s(d, 100));
        assert_eq!(step_score(d, s(d, 5), -1), None);
        assert_eq!(step_score(d, None, 1), s(d, 5));
        let h = ScoreFormat::Point100;
        assert_eq!(step_score(h, s(h, 850), 1), s(h, 860));
        assert_eq!(step_score(h, s(h, 850), 10), s(h, 950));
        assert_eq!(step_score(h, s(h, 950), 10), s(h, 1000));
        assert_eq!(step_score(h, s(h, 50), -10), None);
        let st = ScoreFormat::Point5;
        assert_eq!(step_score(st, s(st, 30), 1), s(st, 40));
        assert_eq!(step_score(st, s(st, 50), 1), s(st, 50));
        assert_eq!(step_score(st, None, 1), s(st, 10));
        assert_eq!(
            step_score(ScoreFormat::Point3, s(ScoreFormat::Point3, 10), -1),
            None
        );
    }

    #[test]
    fn the_digit_keys_pick_in_the_one_click_formats() {
        let t = ScoreFormat::Point10;
        assert_eq!(key_score(t, "7"), s(t, 70));
        assert_eq!(key_score(t, "0"), s(t, 100));
        assert_eq!(
            key_score(ScoreFormat::Point5, "4"),
            s(ScoreFormat::Point5, 40)
        );
        assert_eq!(key_score(ScoreFormat::Point5, "6"), None);
        assert_eq!(
            key_score(ScoreFormat::Point3, "3"),
            s(ScoreFormat::Point3, 30)
        );
        assert_eq!(key_score(ScoreFormat::Point3, "0"), None);
        assert_eq!(key_score(ScoreFormat::Point100, "5"), None);
        assert_eq!(key_score(t, "a"), None);
    }

    #[test]
    fn typed_scores_read_back_as_shown() {
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(parse_score(d, "8,5"), Some(s(d, 85)));
        assert_eq!(parse_score(d, ""), Some(None));
        assert_eq!(parse_score(d, "abc"), None);
        assert_eq!(parse_score(d, "11"), None);
        for t in 1..=100 {
            let shown = field_text(d, s(d, t));
            assert_eq!(parse_score(d, &shown), Some(s(d, t)), "{shown}");
        }
        let h = ScoreFormat::Point100;
        for t in (10..=1000).step_by(10) {
            let shown = field_text(h, s(h, t));
            assert_eq!(parse_score(h, &shown), Some(s(h, t)), "{shown}");
        }
        assert_eq!(
            field_text(ScoreFormat::Point5, s(ScoreFormat::Point5, 40)),
            ""
        );
    }

    #[test]
    fn the_slider_maps_the_whole_scale_on_the_steps() {
        let d = ScoreFormat::Point10Decimal;
        assert_eq!(at_fraction(d, 0.85), s(d, 85));
        assert_eq!(at_fraction(d, 0.84), s(d, 85));
        assert_eq!(at_fraction(d, 0.0), None);
        assert_eq!(at_fraction(d, 2.0), s(d, 100));
        assert!((fraction(d, s(d, 85)) - 0.85).abs() < 1e-6);
        let h = ScoreFormat::Point100;
        assert_eq!(at_fraction(h, 0.5), s(h, 500));
    }

    fn values() -> EntryValues {
        EntryValues {
            status: Some(Dom::Planning),
            ..EntryValues::default()
        }
    }

    fn day(y: u16, m: u8, d: u8) -> FuzzyDate {
        FuzzyDate::ymd(y, m, d).unwrap()
    }

    #[test]
    fn edits_carry_the_services_side_effects() {
        let facts = WorkFacts {
            total: Some(3),
            volumes: None,
            manga: false,
        };
        let mut v = values();
        edit(&mut v, &EntryChange::Progress(1), facts, day(2026, 12, 18));
        assert_eq!(v.status, Some(Dom::Current));
        assert_eq!(v.started, Some(day(2026, 12, 18)));
        edit(&mut v, &EntryChange::Progress(3), facts, day(2026, 12, 19));
        assert_eq!(v.status, Some(Dom::Completed));
        assert_eq!(v.completed, Some(day(2026, 12, 19)));
    }

    /// Lays `plan` on `now` as the services do, side effects included.
    fn sent(now: &EntryValues, plan: &[EntryChange], facts: WorkFacts) -> EntryValues {
        let mut v = now.clone();
        for c in plan {
            edit(&mut v, c, facts, day(2026, 12, 18));
        }
        v
    }

    #[test]
    fn planning_one_more_and_back_to_planning_stays_planning() {
        let facts = WorkFacts {
            total: Some(12),
            volumes: None,
            manga: false,
        };
        let base = values();
        let mut draft = base.clone();
        edit(
            &mut draft,
            &EntryChange::Progress(1),
            facts,
            day(2026, 12, 18),
        );
        assert_eq!(draft.status, Some(Dom::Current), "the dialog followed");
        draft.apply(&EntryChange::Status(Dom::Planning));
        let goal = target(&base, &base, &draft);
        let plan = plan(&base, &goal, facts, day(2026, 12, 18));
        assert_eq!(sent(&base, &plan, facts), draft, "{plan:?}");
    }

    #[test]
    fn a_finish_date_cleared_after_completed_stays_clear() {
        let facts = WorkFacts {
            total: Some(12),
            volumes: None,
            manga: false,
        };
        let base = EntryValues {
            status: Some(Dom::Current),
            progress: 5,
            ..EntryValues::default()
        };
        let mut draft = base.clone();
        edit(
            &mut draft,
            &EntryChange::Status(Dom::Completed),
            facts,
            day(2026, 12, 18),
        );
        assert_eq!(draft.completed, Some(day(2026, 12, 18)));
        draft.completed = None;
        let goal = target(&base, &base, &draft);
        let plan = plan(&base, &goal, facts, day(2026, 12, 18));
        let left = sent(&base, &plan, facts);
        assert_eq!(left, draft, "{plan:?}");
        assert_eq!(left.completed, None);
    }

    #[test]
    fn save_keeps_what_came_in_for_fields_left_alone() {
        let base = values();
        let mut fresh = base.clone();
        fresh.notes = "from the tracker".into();
        fresh.lists.insert("Comfort".into());
        let mut draft = base.clone();
        draft.repeat = 2;
        draft.lists.insert("Rewatch".into());
        let goal = target(&fresh, &base, &draft);
        assert_eq!(goal.notes, "from the tracker");
        assert_eq!(goal.repeat, 2);
        assert_eq!(
            goal.lists.iter().map(String::as_str).collect::<Vec<_>>(),
            ["Comfort", "Rewatch"]
        );
        let facts = WorkFacts {
            total: None,
            volumes: None,
            manga: false,
        };
        let plan = plan(&fresh, &goal, facts, day(2026, 12, 18));
        assert_eq!(sent(&fresh, &plan, facts), goal);
        assert_eq!(plan.len(), 2, "the rewatches and the list: {plan:?}");
    }

    #[test]
    fn save_sends_one_change_per_field_status_first() {
        let before = values();
        let mut after = before.clone();
        after.progress = 4;
        after.status = Some(Dom::Current);
        after.lists.insert("A".into());
        after.notes = "x".into();
        let out = changes(&before, &after);
        assert_eq!(out[0], EntryChange::Status(Dom::Current));
        assert!(out.contains(&EntryChange::Progress(4)));
        assert!(out.contains(&EntryChange::Notes("x".into())));
        assert!(out.contains(&EntryChange::List {
            name: "A".into(),
            member: true
        }));
        assert_eq!(out.len(), 4);
        assert_eq!(changes(&before, &before), []);
        let mut back = after.clone();
        back.lists.clear();
        assert_eq!(
            changes(&after, &back),
            [EntryChange::List {
                name: "A".into(),
                member: false
            }]
        );
    }

    #[test]
    fn dates_read_as_typed_and_show_as_they_read() {
        assert_eq!(parse_date("2026-10-04"), Some(Some(day(2026, 10, 4))));
        assert_eq!(parse_date("2026/10/04"), Some(Some(day(2026, 10, 4))));
        assert_eq!(
            parse_date("2026-10"),
            Some(FuzzyDate::new(2026, Some(10), None).ok())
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
        assert!(today().is_some());
        // Without a year, as the tracker may hold it.
        let yearless = parse_date("--10-04").expect("a date").expect("not empty");
        assert_eq!(date_text(Some(yearless)), "--10-04");
        assert_eq!(yearless.year(), None);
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
        assert_eq!(row.fit(&[60.0, 60.0], |_| 40.0), 2);
        let many = vec![80.0; 30];
        let shown = row.fit(&many, |_| 40.0);
        assert!(shown < 30);
        let items = std::iter::once(50.0)
            .chain(many[..shown].iter().copied())
            .chain([40.0, 100.0]);
        assert!(row.lines(items) <= 2);
        let items = std::iter::once(50.0)
            .chain(many[..=shown].iter().copied())
            .chain([40.0, 100.0]);
        assert!(row.lines(items) > 2, "one more would not fit");
        let bare = ChipRow {
            tail: Vec::new(),
            ..row.clone()
        };
        assert_eq!(bare.fit(&[900.0], |_| 40.0), 1);
        assert_eq!(row.fit(&[900.0], |_| 40.0), 0);
        assert_eq!(row.fit(&[], |_| 40.0), 0);
    }
}
