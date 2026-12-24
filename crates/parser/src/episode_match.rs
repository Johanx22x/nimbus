// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which tracker entry and which episodes an anime release covers (M3
//! plan, PR 8; ADR 0023).
//!
//! [`match_release`] takes a parsed [`AnimeRelease`], the tracker entry
//! the user is looking at ([`Target`]) and its season chain ([`Chain`]),
//! and says what the release covers, how sure that is ([`Confidence`])
//! and why ([`Reason`]). Pure: no I/O, no clock, and linear in the
//! chain's length. Ids are the caller's (`tracker::RemoteId` in the app);
//! the chain is filled from `tracker::SeasonChain`, since this crate
//! does not depend on the tracker.
//!
//! # Rules
//!
//! - **Absolute numbers.** A name with no season numbers its episodes
//!   from the first season on, or from the target's own first episode.
//!   The chain maps the first reading by the rules of
//!   [`domain::absolute`]: `Title - 27` is episode 3 of the second
//!   season's entry when the first has a final count of 24. When the
//!   target is the first season the two readings agree. When it is a
//!   later season and both readings exist, the match is
//!   [`Confidence::Ambiguous`] with the target's own reading first.
//! - **Seasons.** `S2 - 03` is episode 3 of the chain's second season.
//!   A number past that season's count is tried as an absolute number
//!   that falls inside it (`S2 - 27`), and also as running on into the
//!   next entries, as for a season the tracker keeps as two cours
//!   (`S2 - 13` on entries of 12, 12 and 12). A part above 1 (`Season 2
//!   Part 2 - 01`) is read as the next entry from its episode 1, or as
//!   the season's own entry with the numbers as given; numbered on past
//!   the season's entry (`Part 2 - 13`), as running on. When both
//!   readings fit the match is [`Confidence::Ambiguous`]: the one inside
//!   known totals first, else the next entry first for a part and the
//!   season's entry first otherwise. When neither fits, no match.
//!   Without a usable chain the season cannot be checked and the
//!   target's own numbers are taken, as a likely match at best.
//! - **Batches.** A range is split over the seasons it crosses, one
//!   [`Span`] per entry. A batch with no numbers covers the seasons it
//!   names, or the whole target, when their counts are known.
//!   A release a feed lists with no number and no batch marker
//!   (`Example Show (BD 1080p)`) is read as such a batch only by
//!   [`match_listed`], when the name's tags or the release's size say it
//!   holds several episodes and the season is certain; never for the
//!   name of a file inside a release. Disc volumes (`Volume 1-3`) hold
//!   unknown episodes and match nothing.
//! - **Totals.** Nothing is ever matched past a known total: a range is
//!   cut at it ([`Reason::ClampedToTotal`]), a number past it does not
//!   match. A season still airing uses its planned count, if any, as the
//!   total. An unknown total lets any number through, as likely only.
//! - **Extras.** Specials, OVAs, films and recaps never cover regular
//!   episodes: they match only a target of their own kind. Season 0 is
//!   the specials. A decimal (`12.5`) is an interstitial special and
//!   episode 0 a prologue, both kept apart from the regular episodes.
//!   Creditless openings and endings and previews are not episodes.
//! - **Versions.** The version rides along; [`EpisodeMatch::replaces`]
//!   says that a `v2` takes the place of the `v1` covering the same.
//!
//! [`status`] then compares one reading with what the library has and
//! the tracker's progress: new, partly new, owned or watched.

use std::collections::BTreeSet;

use domain::episode::{EpisodeNumber, EpisodeRange, Season};
use domain::library::Number as DomainNumber;

use crate::anime::{AnimeRelease, Kind};
use crate::episodes;
use crate::manga::{self, NumberRange};

/// What kind of entry the target is, from its tracker format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// A season: TV, short TV, or a web series that counts as one.
    Series,
    /// A special.
    Special,
    /// An OVA, OAD or ONA released as extras.
    Ova,
    /// A film.
    Movie,
}

/// The tracker entry a release is matched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target<Id> {
    /// Its id.
    pub id: Id,
    /// What kind of entry it is.
    pub kind: EntryKind,
    /// Its episode count as the tracker gives it, final or planned;
    /// `None` (or 0) when unknown.
    pub episodes: Option<u32>,
}

/// One season of a [`Chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainSeason<Id> {
    /// The season's entry.
    pub id: Id,
    /// Its episode count as the tracker gives it, final or planned;
    /// `None` (or 0) when unknown.
    pub episodes: Option<u32>,
    /// The count is final (`tracker::ChainWork::final_episodes`): only
    /// then does it take part in absolute numbers.
    pub final_count: bool,
}

impl<Id> ChainSeason<Id> {
    /// The count absolute numbers use: final and above zero.
    fn counted(&self) -> Option<u32> {
        self.total().filter(|_| self.final_count)
    }

    /// The count nothing is matched past: known and above zero.
    fn total(&self) -> Option<u32> {
        self.episodes.filter(|n| *n > 0)
    }
}

/// The seasons of a show in order, first season first: the entries of
/// `tracker::SeasonChain` that count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain<Id> {
    /// The seasons, in order.
    pub seasons: Vec<ChainSeason<Id>>,
    /// The chain was cut before its first season: earlier seasons may
    /// exist, so neither season numbers nor absolute numbers are known.
    pub cut_before: bool,
}

impl<Id: Clone + PartialEq> Chain<Id> {
    /// No chain is known.
    #[must_use]
    pub fn unknown() -> Self {
        Self {
            seasons: Vec::new(),
            cut_before: true,
        }
    }

    /// Whether season and absolute numbers can be placed on it.
    fn usable(&self) -> bool {
        !self.cut_before && !self.seasons.is_empty()
    }

    fn counted(&self) -> impl Iterator<Item = (usize, Option<u32>)> + '_ {
        self.seasons.iter().map(ChainSeason::counted).enumerate()
    }

    /// The season and episode that absolute episode `absolute` is, by
    /// [`domain::absolute::map_absolute`]; `None` when the chain is cut
    /// before its start or the number cannot be told. A season's planned
    /// count is not checked here: [`match_release`] does that.
    #[must_use]
    pub fn map_absolute(&self, absolute: u32) -> Option<(Id, u32)> {
        if self.cut_before {
            return None;
        }
        let (i, episode) = domain::absolute::map_absolute(self.counted(), absolute)?;
        Some((self.seasons[i].id.clone(), episode))
    }

    /// The absolute number of episode `episode` of season `id`: the
    /// inverse of [`Self::map_absolute`].
    #[must_use]
    pub fn to_absolute(&self, id: &Id, episode: u32) -> Option<u32> {
        if self.cut_before {
            return None;
        }
        let i = self.seasons.iter().position(|s| s.id == *id)?;
        domain::absolute::to_absolute(self.counted(), &i, episode)
    }
}

/// How sure a match is, worst first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    /// Nothing the release covers could be placed.
    NoMatch,
    /// More than one reading fits; the user decides.
    Ambiguous,
    /// One reading, resting on something unchecked (see the reasons).
    Likely,
    /// One reading, placed with no guess: every number inside a known
    /// count (final, or planned for a season still airing), and any
    /// absolute number mapped through final counts only.
    Exact,
}

/// Regular episodes of one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span<Id> {
    /// The entry.
    pub entry: Id,
    /// Its season number, when the chain or the name gives it.
    pub season: Option<Season>,
    /// The episodes, in the entry's own numbering.
    pub episodes: EpisodeRange,
}

/// Material that is not a regular episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtraKind {
    /// A special, or an episode of season 0.
    Special,
    /// An OVA, OAD or ONA.
    Ova,
    /// A film.
    Movie,
    /// A recap.
    Recap,
    /// A decimal episode such as `12.5`, between two regular ones.
    Interstitial,
    /// Episode 0.
    Prologue,
}

/// An extra of one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra<Id> {
    /// The entry.
    pub entry: Id,
    /// What it is.
    pub kind: ExtraKind,
    /// Its numbers: within the extras of a special or OVA entry, or, for
    /// an interstitial or prologue, beside the entry's regular
    /// episodes. `None` for an unnumbered film.
    pub episodes: Option<EpisodeRange>,
}

/// What one reading of a release covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage<Id> {
    /// Regular episodes, one span per entry, in chain order.
    Episodes(Vec<Span<Id>>),
    /// An extra; never counted as regular episodes.
    Extra(Extra<Id>),
}

/// Why a match is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// An entry's count is unknown, so numbers past it cannot be checked.
    TotalUnknown,
    /// The numbers went through or into a season still airing: its count
    /// is not final.
    CountNotFinal,
    /// Absolute numbers were mapped onto another season's entry.
    MappedAcrossChain,
    /// The release covers more than one season.
    SpansSeasons,
    /// No usable chain: the numbers were taken as the target's own.
    ChainUnknown,
    /// The name gives a season the chain cannot check.
    SeasonNotChecked,
    /// The name gives a season and an absolute number inside it.
    SeasonWithAbsoluteNumber,
    /// The name's season numbers were read as running on past its
    /// entry into the next ones: a season the tracker keeps as more than
    /// one entry, such as two cours.
    SeasonContinued,
    /// The seasons a range was split over are not the ones the name
    /// gives.
    SeasonsDisagree,
    /// A range was cut at a known total.
    ClampedToTotal,
    /// A batch with no numbers was taken for whole seasons.
    WholeSeasons,
    /// A batch names seasons past the end of the chain; they were left
    /// out.
    SeasonsPastChain,
    /// A batch with no numbers and no season was taken for the whole
    /// target.
    WholeEntryAssumed,
    /// A regular release was matched to an extras entry, whose own
    /// releases often carry no kind.
    UnmarkedKind,
    /// An extra was matched to an entry of its kind.
    ExtraOfEntry,
    /// A decimal episode: an interstitial special.
    Decimal,
    /// Episode 0: a prologue, apart from the regular episodes.
    EpisodeZero,
    /// The parser guessed the episode number.
    GuessedNumber,
    /// The name gives a part or cour above 1: with a season, read as the
    /// next entry or the season continued; without, not mapped.
    PartMarker,
    /// The name carries an ONA marker.
    OnaMarker,
    /// Both the target's own numbers and absolute numbers fit.
    RelativeOrAbsolute,
    /// A number lies past every known total.
    PastTotal,
    /// The name's season is not on the chain.
    SeasonNotInChain,
    /// A special, OVA, film or recap, and the target is not of its kind.
    ExtraKind,
    /// A creditless opening or ending, or a preview.
    NotAnEpisode,
    /// The name has no episode number and is no batch.
    NoNumber,
    /// The name gives disc volumes (`Volume 1-3`) and no episodes: which
    /// episodes a volume holds is not known.
    Volumes,
    /// A release a feed lists, with no number and no batch marker, read
    /// as a whole-season pack: see [`match_listed`].
    UnnumberedPack,
    /// A number too large to keep.
    OutOfRange,
    /// A range with decimal ends.
    DecimalRange,
}

impl Reason {
    /// The best confidence a single reading with this reason can have.
    #[must_use]
    pub fn ceiling(self) -> Confidence {
        match self {
            Self::MappedAcrossChain | Self::SpansSeasons => Confidence::Exact,
            Self::TotalUnknown
            | Self::CountNotFinal
            | Self::ChainUnknown
            | Self::SeasonNotChecked
            | Self::SeasonWithAbsoluteNumber
            | Self::SeasonContinued
            | Self::SeasonsDisagree
            | Self::ClampedToTotal
            | Self::WholeSeasons
            | Self::SeasonsPastChain
            | Self::WholeEntryAssumed
            | Self::UnmarkedKind
            | Self::ExtraOfEntry
            | Self::Decimal
            | Self::EpisodeZero
            | Self::GuessedNumber
            | Self::PartMarker
            | Self::OnaMarker
            | Self::UnnumberedPack => Confidence::Likely,
            Self::RelativeOrAbsolute => Confidence::Ambiguous,
            Self::PastTotal
            | Self::SeasonNotInChain
            | Self::ExtraKind
            | Self::NotAnEpisode
            | Self::NoNumber
            | Self::Volumes
            | Self::OutOfRange
            | Self::DecimalRange => Confidence::NoMatch,
        }
    }
}

/// What a release covers for one target, how sure, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeMatch<Id> {
    readings: Vec<Coverage<Id>>,
    reasons: Vec<Reason>,
    version: u8,
}

impl<Id: PartialEq> EpisodeMatch<Id> {
    /// How sure the match is: no reading is [`Confidence::NoMatch`], two
    /// or more [`Confidence::Ambiguous`], one the lowest
    /// [ceiling](Reason::ceiling) of its reasons.
    #[must_use]
    pub fn confidence(&self) -> Confidence {
        match self.readings.len() {
            0 => Confidence::NoMatch,
            1 => self
                .reasons
                .iter()
                .map(|r| r.ceiling())
                .min()
                .unwrap_or(Confidence::Exact),
            _ => Confidence::Ambiguous,
        }
    }

    /// The readings, best first: none, one, or the alternatives of an
    /// ambiguous match.
    #[must_use]
    pub fn readings(&self) -> &[Coverage<Id>] {
        &self.readings
    }

    /// The first reading, if any.
    #[must_use]
    pub fn best(&self) -> Option<&Coverage<Id>> {
        self.readings.first()
    }

    /// Why, each reason once, in the order found.
    #[must_use]
    pub fn reasons(&self) -> &[Reason] {
        &self.reasons
    }

    /// The release version; 1 when the name gives none.
    #[must_use]
    pub fn version(&self) -> u8 {
        self.version
    }

    /// Whether this release takes the place of `older`: it covers the
    /// same, and has a higher version.
    #[must_use]
    pub fn replaces(&self, older: &Self) -> bool {
        !self.readings.is_empty() && self.readings == older.readings && self.version > older.version
    }
}

/// What the user has of one entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryHoldings {
    /// The episode numbers in the library, regular and extra.
    pub owned: BTreeSet<EpisodeNumber>,
    /// The tracker's progress: regular episodes 1 to this are watched.
    pub watched: u32,
}

/// What the user has of what a reading covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    /// None of it is in the library or watched.
    New,
    /// Some of it is in the library or watched.
    PartlyNew,
    /// All of it is in the library or watched, and not all of it
    /// watched: a watched episode the library lacks is not new.
    Owned,
    /// All of it is watched.
    Watched,
    /// It has no numbers to compare: an unnumbered film, or no spans.
    Unknown,
}

/// Compares `coverage` with `holdings`, each entry's at most once; an
/// entry not listed has nothing. Episodes count as watched up to the
/// tracker's progress of their entry: regular episodes, and the specials,
/// OVAs, films and recaps of an entry of their kind, whose progress
/// counts them. Interstitials and prologues sit beside the regular
/// episodes, which the progress counts, so they count only as owned.
/// Linear in the holdings and the episodes the library has inside the
/// coverage, not in the coverage's length. The same as
/// [`counts`]`(..).status()`.
#[must_use]
pub fn status<Id: PartialEq>(coverage: &Coverage<Id>, holdings: &[(Id, EntryHoldings)]) -> Status {
    counts(coverage, holdings).status()
}

/// What [`status`] counts of `coverage`: its whole episodes, how many
/// the user has (in the library or watched), and how many are watched,
/// by the rules of [`status`]. All zero for a coverage with no numbers.
#[must_use]
pub fn counts<Id: PartialEq>(coverage: &Coverage<Id>, holdings: &[(Id, EntryHoldings)]) -> Counts {
    let empty = EntryHoldings::default();
    let of = |id: &Id| {
        holdings
            .iter()
            .find(|(entry, _)| entry == id)
            .map_or(&empty, |(_, h)| h)
    };
    let mut tally = Counts::default();
    match coverage {
        Coverage::Episodes(spans) => {
            for span in spans {
                tally.add(of(&span.entry), span.episodes, true);
            }
        }
        Coverage::Extra(extra) => {
            let Some(range) = extra.episodes else {
                return Counts::default();
            };
            let own_numbers = matches!(
                extra.kind,
                ExtraKind::Special | ExtraKind::Ova | ExtraKind::Movie | ExtraKind::Recap
            );
            let h = of(&extra.entry);
            if range.is_single() && !is_whole(range.start()) {
                tally.total = 1;
                tally.have = u64::from(h.owned.contains(&range.start()));
            } else {
                tally.add(h, range, own_numbers);
            }
        }
    }
    tally
}

/// Whether `n` is a whole episode number.
fn is_whole(n: EpisodeNumber) -> bool {
    n.number().thousandths().is_multiple_of(1000)
}

/// What [`counts`] gives: the episodes a coverage holds, had, and
/// watched. `watched <= have <= total`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Counts {
    /// The episodes covered: whole ones, or one interstitial.
    pub total: u64,
    /// Those in the library or watched.
    pub have: u64,
    /// Those watched.
    pub watched: u64,
}

impl Counts {
    /// Adds the whole episodes of `range` in an entry with holdings `h`;
    /// the progress counts only when `progress` is set.
    fn add(&mut self, h: &EntryHoldings, range: EpisodeRange, progress: bool) {
        let (lo, hi) = (range.start().number().floor(), range.end().number().floor());
        let watched = if progress { h.watched } else { 0 };
        self.total += u64::from(hi - lo) + 1;
        // The progress covers episodes 1 to `watched`, never episode 0.
        let first = lo.max(1);
        let seen = if watched < first {
            0
        } else {
            u64::from(watched.min(hi) - first) + 1
        };
        self.watched += seen;
        // Owned episodes the progress does not cover add to what is had.
        let owned = h
            .owned
            .range(range.start()..=range.end())
            .filter(|n| is_whole(**n))
            .filter(|n| {
                let n = n.number().floor();
                n == 0 || n > watched
            })
            .count();
        self.have += seen + u64::try_from(owned).unwrap_or(u64::MAX);
    }

    /// The status these counts make.
    #[must_use]
    pub fn status(self) -> Status {
        if self.total == 0 {
            Status::Unknown
        } else if self.watched == self.total {
            Status::Watched
        } else if self.have >= self.total {
            Status::Owned
        } else if self.have > 0 {
            Status::PartlyNew
        } else {
            Status::New
        }
    }
}

/// Matches `release` for `target` on `chain`, by the rules of the
/// [module](self). For a name of a file inside a release: an unnumbered
/// name is never read as a pack here ([`match_listed`] does that for a
/// release a feed lists).
#[must_use]
pub fn match_release<Id: Clone + PartialEq>(
    release: &AnimeRelease,
    target: &Target<Id>,
    chain: &Chain<Id>,
) -> EpisodeMatch<Id> {
    matched(release, target, chain, None)
}

/// What a feed says of a release besides its name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Listing {
    /// Its size in bytes, when the feed gives one.
    pub size: Option<u64>,
}

/// Bytes an episode takes at least, for [`match_listed`] to read an
/// unnumbered release's size as several episodes: 0.6 × 250 MB, a
/// lean 1080p episode of 24 minutes.
pub const PACK_BYTES_PER_EPISODE: u64 = 150_000_000;

/// Matches `release`, a whole release a feed lists as `listing`, for
/// `target` on `chain`: as [`match_release`], and besides, a name with
/// no episode number, no batch marker and no kind word is read as a
/// whole-season pack ([`Reason::UnnumberedPack`], likely at best) when
/// every one of these holds:
///
/// - the target is a series;
/// - the name gives a season, which is placed on a usable chain; or it
///   gives none, and the chain is usable and holds one season only, the
///   target (on a longer chain the season cannot be told);
/// - every season it covers has a known count above one;
/// - the name gives a source, resolution or codec tag, or the listing's
///   size reaches [`PACK_BYTES_PER_EPISODE`] times the episodes covered.
///
/// A name with disc volumes ([`Reason::Volumes`]) is never a pack.
#[must_use]
pub fn match_listed<Id: Clone + PartialEq>(
    release: &AnimeRelease,
    target: &Target<Id>,
    chain: &Chain<Id>,
    listing: Listing,
) -> EpisodeMatch<Id> {
    matched(release, target, chain, Some(listing))
}

fn matched<Id: Clone + PartialEq>(
    release: &AnimeRelease,
    target: &Target<Id>,
    chain: &Chain<Id>,
    listing: Option<Listing>,
) -> EpisodeMatch<Id> {
    let mut m = Matcher {
        target,
        chain,
        part: release.part.filter(|p| *p > 1),
        listing,
        notes: Vec::new(),
    };
    let attempts = m.readings(release);
    let mut reasons = Vec::new();
    let mut readings = Vec::new();
    let mut failures = Vec::new();
    for attempt in attempts {
        match attempt {
            Ok(r) => {
                if !readings.contains(&r.coverage) {
                    readings.push(r.coverage);
                    reasons.extend(r.reasons);
                }
            }
            Err(reason) => failures.push(reason),
        }
    }
    if readings.is_empty() {
        reasons = failures;
    }
    let mut all = m.notes;
    all.extend(reasons);
    let mut unique = Vec::new();
    for r in all {
        if !unique.contains(&r) {
            unique.push(r);
        }
    }
    EpisodeMatch {
        readings,
        reasons: unique,
        version: release.version.unwrap_or(1),
    }
}

/// One reading and the reasons it rests on.
struct Reading<Id> {
    coverage: Coverage<Id>,
    reasons: Vec<Reason>,
}

type Attempt<Id> = Result<Reading<Id>, Reason>;

struct Matcher<'a, Id> {
    target: &'a Target<Id>,
    chain: &'a Chain<Id>,
    /// The part or cour the name gives, when above 1.
    part: Option<u32>,
    /// What the feed says of the release, when it is one a feed lists.
    listing: Option<Listing>,
    /// Reasons that hold whatever the reading.
    notes: Vec<Reason>,
}

/// What the release kind makes of a release.
enum Class {
    Regular,
    Extra(ExtraKind),
    NotEpisode,
}

fn class(kind: Kind) -> Class {
    match kind {
        Kind::Regular | Kind::Ona => Class::Regular,
        Kind::Special => Class::Extra(ExtraKind::Special),
        Kind::Ova | Kind::Oad => Class::Extra(ExtraKind::Ova),
        Kind::Movie => Class::Extra(ExtraKind::Movie),
        Kind::Recap => Class::Extra(ExtraKind::Recap),
        Kind::CreditlessOpening | Kind::CreditlessEnding | Kind::Preview => Class::NotEpisode,
    }
}

fn whole_range(start: u32, end: u32) -> Result<EpisodeRange, Reason> {
    let n = |x| EpisodeNumber::whole(x).ok_or(Reason::OutOfRange);
    EpisodeRange::new(n(start)?, n(end)?).ok_or(Reason::OutOfRange)
}

/// The season number of chain index `i`: `i + 1`.
fn season_at(i: usize) -> Option<Season> {
    u32::try_from(i).ok()?.checked_add(1).map(Season::new)
}

impl<Id: Clone + PartialEq> Matcher<'_, Id> {
    fn note(&mut self, reason: Reason) {
        self.notes.push(reason);
    }

    /// The target's index on the chain, when it is a season of a usable
    /// chain.
    fn position(&self) -> Option<usize> {
        if self.target.kind != EntryKind::Series || !self.chain.usable() {
            return None;
        }
        self.chain
            .seasons
            .iter()
            .position(|s| s.id == self.target.id)
    }

    fn readings(&mut self, r: &AnimeRelease) -> Vec<Attempt<Id>> {
        if r.part.is_some_and(|p| p > 1) {
            self.note(Reason::PartMarker);
        }
        if r.episodes
            .is_some_and(|p| p.confidence == manga::Confidence::Low)
        {
            self.note(Reason::GuessedNumber);
        }
        let seasons = match r.season {
            Some(s) => match episodes::seasons(s) {
                Some(pair) => Some(pair),
                None => return vec![Err(Reason::OutOfRange)],
            },
            None => None,
        };
        match class(r.kind) {
            Class::NotEpisode => return vec![Err(Reason::NotAnEpisode)],
            Class::Extra(kind) => return vec![self.extra(kind, r.episodes.map(|p| p.range))],
            Class::Regular => {
                if r.kind == Kind::Ona {
                    self.note(Reason::OnaMarker);
                }
            }
        }
        if seasons.is_some_and(|(a, b)| a.get() == 0 && b.get() == 0) {
            return vec![self.extra(ExtraKind::Special, r.episodes.map(|p| p.range))];
        }
        let Some(parsed) = r.episodes else {
            if r.volumes.is_some() {
                return vec![Err(Reason::Volumes)];
            }
            if !(r.batch || r.complete)
                && let Some(listing) = self.listing
            {
                return vec![self.pack(r, seasons, listing)];
            }
            return vec![self.unnumbered(r.batch || r.complete, seasons)];
        };
        let range = parsed.range;
        if range.start.thousandths != 0 || range.end.thousandths != 0 {
            if range.is_range() {
                return vec![Err(Reason::DecimalRange)];
            }
            self.note(Reason::Decimal);
            let floor = range.start.whole;
            return self
                .regular(seasons, floor.max(1), floor.max(1))
                .into_iter()
                .map(|a| {
                    a.and_then(|reading| {
                        beside(reading, ExtraKind::Interstitial, |e| {
                            let base = if floor == 0 { 0 } else { e };
                            base.checked_mul(1000)?
                                .checked_add(u32::from(range.start.thousandths))
                        })
                    })
                })
                .collect();
        }
        let (start, end) = (range.start.whole, range.end.whole);
        if start == 0 {
            self.note(Reason::EpisodeZero);
            if end == 0 {
                return self
                    .regular(seasons, 1, 1)
                    .into_iter()
                    .map(|a| {
                        a.and_then(|reading| beside(reading, ExtraKind::Prologue, |_| Some(0)))
                    })
                    .collect();
            }
            return self.regular(seasons, 1, end);
        }
        self.regular(seasons, start, end)
    }

    /// Regular episodes `start..=end`, both at least 1.
    fn regular(
        &mut self,
        seasons: Option<(Season, Season)>,
        start: u32,
        end: u32,
    ) -> Vec<Attempt<Id>> {
        if self.target.kind != EntryKind::Series {
            self.note(Reason::UnmarkedKind);
            return vec![self.relative(start, end)];
        }
        match seasons {
            None => self.seasonless(start, end),
            Some((a, b)) if a == b => self.seasoned(a, start, end),
            Some((a, b)) => vec![self.across_seasons(a, b, start, end)],
        }
    }

    fn seasonless(&mut self, start: u32, end: u32) -> Vec<Attempt<Id>> {
        let Some(k) = self.position() else {
            self.note(Reason::ChainUnknown);
            return vec![self.relative(start, end)];
        };
        let absolute = self.split(start, end);
        if k == 0 {
            return vec![absolute];
        }
        let relative = self.relative(start, end);
        if relative.is_ok() && absolute.is_ok() {
            self.note(Reason::RelativeOrAbsolute);
        }
        vec![relative, absolute]
    }

    /// The count nothing of entry `id` is matched past: the smaller of
    /// `chain_total` and, for the target, its own known count.
    fn bound(&self, id: &Id, chain_total: Option<u32>) -> Option<u32> {
        let own = if *id == self.target.id {
            self.target.episodes.filter(|n| *n > 0)
        } else {
            None
        };
        match (own, chain_total) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The target's total: its own count and its chain season's.
    fn target_bound(&self) -> Option<u32> {
        let on_chain = self
            .chain
            .seasons
            .iter()
            .find(|s| s.id == self.target.id)
            .and_then(ChainSeason::total);
        self.bound(&self.target.id, on_chain)
    }

    /// The target's own episodes `start..=end`, cut at its total.
    fn relative(&self, start: u32, end: u32) -> Attempt<Id> {
        let mut reasons = Vec::new();
        let end = cut(self.target_bound(), start, end, &mut reasons)?;
        let span = Span {
            entry: self.target.id.clone(),
            season: self.position().and_then(season_at),
            episodes: whole_range(start, end)?,
        };
        Ok(Reading {
            coverage: Coverage::Episodes(vec![span]),
            reasons,
        })
    }

    /// Absolute episodes `start..=end` split over the chain's seasons.
    fn split(&self, start: u32, end: u32) -> Attempt<Id> {
        let seasons = &self.chain.seasons;
        let (first, from) =
            domain::absolute::map_absolute(self.chain.counted(), start).ok_or(Reason::PastTotal)?;
        let mut reasons = Vec::new();
        let (last, to) = if let Some(at) = domain::absolute::map_absolute(self.chain.counted(), end)
        {
            at
        } else {
            // Past the last season, every count on the way final.
            reasons.push(Reason::ClampedToTotal);
            let last = seasons.len() - 1;
            (last, seasons[last].counted().ok_or(Reason::PastTotal)?)
        };
        let mut spans = Vec::new();
        for (i, season) in seasons.iter().enumerate().take(last + 1).skip(first) {
            let lo = if i == first { from } else { 1 };
            let mut hi = if i == last {
                to
            } else {
                season.counted().ok_or(Reason::PastTotal)?
            };
            if season.counted().is_none() {
                reasons.push(Reason::CountNotFinal);
            }
            hi = cut(self.bound(&season.id, season.total()), lo, hi, &mut reasons)?;
            if season.id != self.target.id {
                reasons.push(Reason::MappedAcrossChain);
            }
            spans.push(Span {
                entry: season.id.clone(),
                season: season_at(i),
                episodes: whole_range(lo, hi)?,
            });
        }
        if spans.len() > 1 {
            reasons.push(Reason::SpansSeasons);
        }
        Ok(Reading {
            coverage: Coverage::Episodes(spans),
            reasons,
        })
    }

    /// Episodes `start..=end` of a name that gives one season. With a
    /// part above 1, or a number past the season's entry, a season the
    /// tracker splits over entries is read both ways: the season's entry
    /// ([`Self::in_season`], or for a part its own numbers) and the
    /// numbers run on into the next entries ([`Self::continued`]). The
    /// reading inside known totals comes first; on a tie, the next entry
    /// for a part, the season's entry otherwise.
    fn seasoned(&self, season: Season, start: u32, end: u32) -> Vec<Attempt<Id>> {
        let index = usize::try_from(season.get())
            .ok()
            .and_then(|s| s.checked_sub(1))
            .filter(|i| *i < self.chain.seasons.len());
        let Some(i) = index.filter(|_| self.chain.usable()) else {
            return vec![self.in_season(season, start, end)];
        };
        let entry = &self.chain.seasons[i];
        let total = self.bound(&entry.id, entry.total());
        let (own, next, next_first) = if self.part.is_some() {
            let own = self.own(i, start, end);
            // Numbered on from part one past the entry: the numbers run
            // on; numbered afresh: the next entry from its episode 1.
            let next = if total.is_some_and(|t| start > t) {
                self.continued(i, start, end)
            } else if i + 1 < self.chain.seasons.len() {
                self.continued(i + 1, start, end)
            } else {
                Err(Reason::SeasonNotInChain)
            };
            (own, next, true)
        } else {
            let own = self.in_season(season, start, end);
            if total.is_none_or(|t| end <= t) {
                return vec![own];
            }
            (own, self.continued(i, start, end), false)
        };
        let inside = |a: &Attempt<Id>| {
            a.as_ref().is_ok_and(|r| {
                !r.reasons.contains(&Reason::ClampedToTotal)
                    && !r.reasons.contains(&Reason::TotalUnknown)
            })
        };
        let next_wins = match (inside(&own), inside(&next)) {
            (true, false) => false,
            (false, true) => true,
            _ => next_first,
        };
        if next_wins {
            vec![next, own]
        } else {
            vec![own, next]
        }
    }

    /// Episodes `start..=end` of the season at chain index `i`, as they
    /// are, cut at its total.
    fn own(&self, i: usize, start: u32, end: u32) -> Attempt<Id> {
        let entry = &self.chain.seasons[i];
        let mut reasons = Vec::new();
        let hi = cut(
            self.bound(&entry.id, entry.total()),
            start,
            end,
            &mut reasons,
        )?;
        if entry.id != self.target.id {
            reasons.push(Reason::MappedAcrossChain);
        }
        Ok(Reading {
            coverage: Coverage::Episodes(vec![Span {
                entry: entry.id.clone(),
                season: season_at(i),
                episodes: whole_range(start, hi)?,
            }]),
            reasons,
        })
    }

    /// Episodes `start..=end` counted from the first episode of the
    /// season at chain index `from`, running on into the later ones by
    /// their known counts. An entry with no known count, or one still
    /// airing, takes the rest; past the last entry the range is cut.
    fn continued(&self, from: usize, start: u32, end: u32) -> Attempt<Id> {
        let mut reasons = vec![Reason::SeasonContinued];
        let mut spans = Vec::new();
        let mut before: u32 = 0;
        let mut reached = false;
        for (i, season) in self.chain.seasons.iter().enumerate().skip(from) {
            let total = self.bound(&season.id, season.total());
            let last = match total {
                None => end,
                Some(t) if season.counted().is_none() => before.saturating_add(t).min(end),
                Some(t) => before.checked_add(t).ok_or(Reason::OutOfRange)?.min(end),
            };
            if start <= last {
                let lo = start.max(before.saturating_add(1)) - before;
                let hi = last - before;
                if total.is_none() {
                    reasons.push(Reason::TotalUnknown);
                }
                if season.counted().is_none() {
                    reasons.push(Reason::CountNotFinal);
                }
                if season.id != self.target.id {
                    reasons.push(Reason::MappedAcrossChain);
                }
                spans.push(Span {
                    entry: season.id.clone(),
                    season: season_at(i),
                    episodes: whole_range(lo, hi)?,
                });
            }
            // An entry with no final count hides the ones after it.
            if last == end || season.counted().is_none() {
                reached = last == end;
                break;
            }
            before = last;
        }
        if spans.is_empty() {
            return Err(Reason::PastTotal);
        }
        if !reached {
            reasons.push(Reason::ClampedToTotal);
        }
        if spans.len() > 1 {
            reasons.push(Reason::SpansSeasons);
        }
        Ok(Reading {
            coverage: Coverage::Episodes(spans),
            reasons,
        })
    }

    /// Episodes `start..=end` of season `season` (at least 1).
    fn in_season(&self, season: Season, start: u32, end: u32) -> Attempt<Id> {
        if !self.chain.usable() {
            let mut reading = self.relative(start, end)?;
            reading.reasons.push(Reason::SeasonNotChecked);
            if let Coverage::Episodes(spans) = &mut reading.coverage {
                for span in spans {
                    span.season = Some(season);
                }
            }
            return Ok(reading);
        }
        let i = usize::try_from(season.get())
            .ok()
            .and_then(|s| s.checked_sub(1))
            .ok_or(Reason::SeasonNotInChain)?;
        let entry = self.chain.seasons.get(i).ok_or(Reason::SeasonNotInChain)?;
        let mut reasons = Vec::new();
        let hi = match self.bound(&entry.id, entry.total()) {
            None => {
                reasons.push(Reason::TotalUnknown);
                end
            }
            Some(total) if end <= total => end,
            Some(total) => {
                if let Ok(mut reading) = self.split(start, end)
                    && let Coverage::Episodes(spans) = &reading.coverage
                    && spans.iter().all(|s| s.entry == entry.id)
                {
                    reading.reasons.push(Reason::SeasonWithAbsoluteNumber);
                    return Ok(reading);
                }
                if start > total {
                    return Err(Reason::PastTotal);
                }
                reasons.push(Reason::ClampedToTotal);
                total
            }
        };
        if entry.id != self.target.id {
            reasons.push(Reason::MappedAcrossChain);
        }
        Ok(Reading {
            coverage: Coverage::Episodes(vec![Span {
                entry: entry.id.clone(),
                season: Some(season),
                episodes: whole_range(start, hi)?,
            }]),
            reasons,
        })
    }

    /// Absolute episodes `start..=end` of a name that gives seasons
    /// `a..=b`.
    fn across_seasons(&self, a: Season, b: Season, start: u32, end: u32) -> Attempt<Id> {
        if !self.chain.usable() {
            return Err(Reason::SeasonNotChecked);
        }
        if a.get() == 0 {
            return Err(Reason::SeasonNotInChain);
        }
        let mut reading = self.split(start, end)?;
        if let Coverage::Episodes(spans) = &reading.coverage
            && spans
                .iter()
                .any(|s| s.season.is_none_or(|n| n < a || n > b))
        {
            reading.reasons.push(Reason::SeasonsDisagree);
        }
        Ok(reading)
    }

    /// A release with no episode number.
    fn unnumbered(&self, batch: bool, seasons: Option<(Season, Season)>) -> Attempt<Id> {
        if !batch {
            return Err(Reason::NoNumber);
        }
        let Some((a, b)) = seasons else {
            let total = self.target_bound().ok_or(Reason::TotalUnknown)?;
            let mut reading = self.relative(1, total)?;
            reading.reasons.push(Reason::WholeEntryAssumed);
            return Ok(reading);
        };
        if !self.chain.usable() {
            return Err(Reason::SeasonNotChecked);
        }
        let first = usize::try_from(a.get())
            .ok()
            .and_then(|s| s.checked_sub(1))
            .ok_or(Reason::SeasonNotInChain)?;
        if first >= self.chain.seasons.len() {
            return Err(Reason::SeasonNotInChain);
        }
        let wanted = usize::try_from(b.get() - a.get())
            .unwrap_or(usize::MAX)
            .saturating_add(1);
        let mut reasons = vec![Reason::WholeSeasons];
        if wanted > self.chain.seasons.len() - first {
            reasons.push(Reason::SeasonsPastChain);
        }
        let mut spans = Vec::new();
        for (i, season) in self
            .chain
            .seasons
            .iter()
            .enumerate()
            .skip(first)
            .take(wanted)
        {
            let Some(total) = self.bound(&season.id, season.total()) else {
                reasons.push(Reason::TotalUnknown);
                continue;
            };
            if season.counted().is_none() {
                reasons.push(Reason::CountNotFinal);
            }
            spans.push(Span {
                entry: season.id.clone(),
                season: season_at(i),
                episodes: whole_range(1, total)?,
            });
        }
        if spans.is_empty() {
            return Err(Reason::TotalUnknown);
        }
        if spans.len() > 1 {
            reasons.push(Reason::SpansSeasons);
        }
        Ok(Reading {
            coverage: Coverage::Episodes(spans),
            reasons,
        })
    }

    /// An unnumbered release with no batch marker that a feed lists, read
    /// as whole seasons by the rules of [`match_listed`]; else
    /// [`Reason::NoNumber`].
    fn pack(
        &self,
        r: &AnimeRelease,
        seasons: Option<(Season, Season)>,
        listing: Listing,
    ) -> Attempt<Id> {
        let alone = self.chain.seasons.len() == 1 && self.position() == Some(0);
        let placed = self.target.kind == EntryKind::Series
            && self.chain.usable()
            && self.part.is_none()
            && (seasons.is_some() || alone);
        if !placed {
            return Err(Reason::NoNumber);
        }
        let mut reading = self
            .unnumbered(true, seasons)
            .map_err(|_| Reason::NoNumber)?;
        let Coverage::Episodes(spans) = &reading.coverage else {
            return Err(Reason::NoNumber);
        };
        let lengths = spans.iter().map(|s| {
            u64::from(s.episodes.end().number().floor() - s.episodes.start().number().floor()) + 1
        });
        let mut episodes: u64 = 0;
        for n in lengths {
            if n < 2 {
                return Err(Reason::NoNumber);
            }
            episodes = episodes.saturating_add(n);
        }
        let t = &r.tags;
        let tagged = t.source.is_some() || t.resolution.is_some() || t.video.is_some();
        let sized = listing
            .size
            .is_some_and(|b| b >= episodes.saturating_mul(PACK_BYTES_PER_EPISODE));
        if !(tagged || sized) {
            return Err(Reason::NoNumber);
        }
        reading.reasons.push(Reason::UnnumberedPack);
        Ok(reading)
    }

    /// A special, OVA, film or recap: only for a target of its kind, in
    /// the target's own numbering.
    fn extra(&self, kind: ExtraKind, range: Option<NumberRange>) -> Attempt<Id> {
        let fits = matches!(
            (kind, self.target.kind),
            (ExtraKind::Special | ExtraKind::Recap, EntryKind::Special)
                | (ExtraKind::Ova, EntryKind::Ova)
                | (ExtraKind::Movie, EntryKind::Movie)
        );
        if !fits {
            return Err(Reason::ExtraKind);
        }
        let mut reasons = vec![Reason::ExtraOfEntry];
        let episodes = match range {
            None => None,
            Some(range) => {
                let mut range = episodes::episode_range(range).ok_or(Reason::OutOfRange)?;
                if let Some(total) = self.target_bound() {
                    let top = EpisodeNumber::whole(total).ok_or(Reason::OutOfRange)?;
                    if range.start() > top {
                        return Err(Reason::PastTotal);
                    }
                    if range.end() > top {
                        reasons.push(Reason::ClampedToTotal);
                        range = EpisodeRange::new(range.start(), top).ok_or(Reason::OutOfRange)?;
                    }
                } else {
                    reasons.push(Reason::TotalUnknown);
                }
                Some(range)
            }
        };
        Ok(Reading {
            coverage: Coverage::Extra(Extra {
                entry: self.target.id.clone(),
                kind,
                episodes,
            }),
            reasons,
        })
    }
}

/// `hi` cut at `bound`, noting why; `Err` when `lo` is past it.
fn cut(bound: Option<u32>, lo: u32, hi: u32, reasons: &mut Vec<Reason>) -> Result<u32, Reason> {
    match bound {
        None => {
            reasons.push(Reason::TotalUnknown);
            Ok(hi)
        }
        Some(total) if lo > total => Err(Reason::PastTotal),
        Some(total) if hi > total => {
            reasons.push(Reason::ClampedToTotal);
            Ok(total)
        }
        Some(_) => Ok(hi),
    }
}

/// A one-episode reading turned into an extra beside it, numbered by
/// `number` (thousandths) from the episode it sits by.
fn beside<Id>(
    reading: Reading<Id>,
    kind: ExtraKind,
    number: impl Fn(u32) -> Option<u32>,
) -> Attempt<Id> {
    let Coverage::Episodes(spans) = reading.coverage else {
        return Err(Reason::OutOfRange);
    };
    let [span] = <[Span<Id>; 1]>::try_from(spans).map_err(|_| Reason::OutOfRange)?;
    let at = number(span.episodes.start().number().floor()).ok_or(Reason::OutOfRange)?;
    Ok(Reading {
        coverage: Coverage::Extra(Extra {
            entry: span.entry,
            kind,
            episodes: Some(EpisodeRange::single(EpisodeNumber::new(
                DomainNumber::from_thousandths(at),
            ))),
        }),
        reasons: reading.reasons,
    })
}
