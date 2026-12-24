// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Editing the user's own entry for a work, from its page: what the
//! screens read ([`EntryView`]) and ask for ([`Services::edit_entry`] and
//! the rest), and how a queued edit shows before the tracker has it.
//!
//! Every edit goes through the sync worker into the entry outbox
//! (`entry_edits`, schema version 7), so it is kept offline, sent and
//! retried like reading progress (ADR 0007), and settled by the entry
//! rows of ADR 0016. It shows at once: the services lay the edits the
//! worker holds, and the ones it has not answered yet, over the lists
//! ([`Services::remote`]), so the Library, Home and the work page all
//! show the queued values. An edit the worker or the tracker refuses
//! comes off again, and [`Services::edit_refusal`] says why.
//!
//! A removal waits [`UNDO_WINDOW`] before it is sent: it is queued at
//! once, so a quit inside the window still removes the entry the user
//! saw go, and [`Services::undo_delete`] takes it out of the queue until
//! then. Undo and send both run on the worker thread, so they never race:
//! once the worker has sent it, undo says so (`false`).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use domain::{
    conflict::Keep,
    entry::{
        EntryChange, EntryConflict, EntryField, EntryKey, EntryValues, FieldValue, FormatScore,
        FuzzyDate, InvalidEdit, QueuedEdit, ScoreFormat, WorkFacts,
    },
    time::Timestamp,
};
use gpui::Context;
use tracker::{ListEntry, MediaKind, PartialDate, UserId, sync::WorkKey};

use super::{Changed, Services, convert, model::RemoteSnapshot, session, worker::Command};

/// How long a removal can be undone before it is sent.
pub const UNDO_WINDOW: Duration = Duration::from_secs(10);

/// The entry edits the worker holds for the account signed in, as it
/// last sent them: the queue, the questions and what it knows of the
/// account's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntryEdits {
    /// The account they belong to.
    pub owner: Option<UserId>,
    /// The account's score format, from the last pass; `None` before one
    /// read it.
    pub score_format: Option<ScoreFormat>,
    /// The edits waiting to be sent, oldest first.
    pub edits: Vec<QueuedEdit>,
    /// The fields waiting for the user (ADR 0016, entry fields).
    pub conflicts: Vec<EntryConflict>,
    /// Favourites as the tracker last confirmed them in this run.
    pub favourites: BTreeMap<WorkKey, bool>,
    /// The last request ([`Services::edit_entry`] and the rest) the
    /// worker has handled, by its number.
    pub handled: u64,
}

/// What one request asks the worker for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryRequest {
    /// Queue the user's change and its side effects, which are sent only
    /// with it ([`domain::entry::with_side_effects`]).
    Edit {
        /// What the user changed.
        change: EntryChange,
        /// What it comes with.
        effects: Vec<EntryChange>,
    },
    /// Queue the removal, not to be sent before `not_before`.
    Delete {
        /// The end of the undo window.
        not_before: Timestamp,
    },
    /// Take a queued removal back, if it was not sent.
    UndoDelete,
    /// Make the work a favourite, or not.
    Favourite(bool),
}

/// One request to the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryCommand {
    /// Its number: the worker reports it back in [`EntryEdits::handled`].
    pub seq: u64,
    /// The account whose lists the user was looking at.
    pub owner: UserId,
    /// The work.
    pub key: WorkKey,
    /// What to do.
    pub request: EntryRequest,
}

/// How the entry stands with the tracker, for the line under the
/// header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntrySync {
    /// Nothing is waiting for this work. `at` is when the tracker last
    /// changed the entry, if it says.
    Synced {
        /// When the tracker last changed it.
        at: Option<SystemTime>,
    },
    /// Edits are queued; `offline` when the tracker cannot be reached.
    Waiting {
        /// The last pass could not reach the tracker.
        offline: bool,
    },
    /// A question holds one of its fields: "1 change needs you".
    NeedsYou,
}

/// The user's entry for one work, as the work page shows it: the
/// tracker's values with the queued edits laid over them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryView {
    /// The work.
    pub key: WorkKey,
    /// In the lists (or being added). When not, `values` is empty and
    /// only the favourite can change.
    pub listed: bool,
    /// Every field, queued edits included.
    pub values: EntryValues,
    /// The fields with an edit queued or on its way.
    pub pending: BTreeSet<EntryField>,
    /// The work's length, for the steppers and "of 24".
    pub facts: WorkFacts,
    /// The account's score format: the score control follows it. `None`
    /// until a pass has read it; the score cannot be edited then.
    pub format: Option<ScoreFormat>,
    /// The account's own lists of this kind, in the tracker's order,
    /// names exactly as the tracker has them.
    pub lists: Vec<String>,
    /// A removal is queued: when its undo window ends.
    pub deleting: Option<SystemTime>,
    /// How it stands with the tracker.
    pub sync: EntrySync,
    /// The questions about this work.
    pub conflicts: Vec<EntryConflict>,
}

/// Why the entry cannot be edited now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditBlocked {
    /// No tracker, no editing support, or no sync worker.
    Unavailable,
    /// Nobody is signed in.
    SignedOut,
    /// A token is kept but no account has been confirmed or kept lists
    /// shown yet.
    Unconfirmed,
    /// The work is adult, or not known not to be, and the account does
    /// not show adult works.
    Hidden,
    /// The work is not in the lists: add it first. The favourite does
    /// not need it.
    NotListed,
    /// A removal is queued: undo it first.
    Deleting,
}

/// Why an edit did not stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The value is not one the entry can take.
    Invalid(InvalidEdit),
    /// Not queued: nobody is signed in, or another account is.
    SignedOut,
    /// Not queued: the database or the worker failed.
    Store,
    /// The tracker refused it for good; the message is for the logs and
    /// a calm line.
    Tracker(String),
    /// A list it named is gone from the tracker.
    ListGone,
    /// The undo came too late: the removal was already sent.
    TooLate,
    /// The work is hidden from the account (adult content).
    Hidden,
    /// Its removal is queued: nothing else is.
    Deleting,
    /// The work is not in the lists.
    NotListed,
}

impl From<EditBlocked> for Refused {
    fn from(b: EditBlocked) -> Self {
        match b {
            EditBlocked::Hidden => Self::Hidden,
            EditBlocked::Deleting => Self::Deleting,
            EditBlocked::NotListed => Self::NotListed,
            EditBlocked::Unavailable | EditBlocked::SignedOut | EditBlocked::Unconfirmed => {
                Self::SignedOut
            }
        }
    }
}

/// An edit taken back: its fields show the tracker's values again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRefusal {
    /// The work.
    pub key: WorkKey,
    /// The fields it was for.
    pub fields: Vec<EntryField>,
    /// Why.
    pub why: Refused,
}

/// An edit the services show before the worker has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unanswered {
    /// A field set to a value.
    Set(EntryField, FieldValue),
    /// A removal asked for.
    Delete(Timestamp),
    /// An undo asked for.
    Undo,
    /// A favourite set.
    Favourite(bool),
}

/// The edits the services hold, besides the worker's: asked for and not
/// yet handled.
#[derive(Debug, Clone, Default)]
pub(crate) struct EntryState {
    /// The worker's last word.
    pub(crate) edits: Arc<EntryEdits>,
    /// Requests the worker has not handled yet, by number.
    pub(crate) unanswered: Vec<(u64, WorkKey, Unanswered)>,
    /// The last request number given out.
    pub(crate) seq: u64,
    /// Refusals not dismissed yet, by work.
    pub(crate) refusals: BTreeMap<WorkKey, EditRefusal>,
    /// The lists as the worker sent them, before any edit is laid over.
    pub(crate) raw: Arc<RemoteSnapshot>,
}

/// The domain's key for a work.
#[must_use]
pub fn entry_key(key: WorkKey) -> EntryKey {
    EntryKey {
        kind: convert::to_local_kind(key.kind),
        id: convert::to_domain_remote(key.id),
    }
}

/// The work a domain key names, if its id is the tracker's.
#[must_use]
pub fn work_key(key: &EntryKey) -> Option<WorkKey> {
    Some(WorkKey {
        kind: convert::to_remote_kind(key.kind),
        id: convert::to_remote_id(&key.id)?,
    })
}

/// The domain's date for the tracker's.
#[must_use]
pub fn to_fuzzy(d: Option<PartialDate>) -> Option<FuzzyDate> {
    let d = d?;
    FuzzyDate::from_parts(d.year, d.month, d.day)
}

/// The tracker's date for the domain's.
#[must_use]
pub fn to_partial(d: FuzzyDate) -> PartialDate {
    PartialDate {
        year: d.year(),
        month: d.month(),
        day: d.day(),
    }
}

/// The score `e` shows in `format`: the tracker's own value in its
/// owner's format when it sent one, else its 100-point copy converted.
#[must_use]
pub fn entry_score(e: &ListEntry, format: Option<ScoreFormat>) -> Option<FormatScore> {
    let points = e.score.map(tracker::Score::points);
    match format {
        Some(f) => e
            .format_score
            .and_then(|t| FormatScore::new(f, t))
            .or_else(|| points.and_then(|p| FormatScore::from_points(f, p))),
        None => points.and_then(|p| FormatScore::from_points(ScoreFormat::Point100, p)),
    }
}

/// Every field of `e`, in `format`.
#[must_use]
pub fn values_of(e: &ListEntry, format: Option<ScoreFormat>) -> EntryValues {
    EntryValues {
        status: Some(convert::to_domain_status(e.status)),
        progress: e.progress.count,
        volumes: e.progress.volumes,
        score: entry_score(e, format),
        started: to_fuzzy(e.details.started),
        completed: to_fuzzy(e.details.completed),
        repeat: e.details.repeat,
        notes: e.details.notes.clone().unwrap_or_default(),
        private: e.details.private,
        hidden: e.hidden_from_status_lists,
        lists: e.custom_lists.iter().cloned().collect(),
    }
}

/// `e` with `v`'s values. A status of `None` is not written: the caller
/// drops the entry.
pub fn write_values(e: &mut ListEntry, v: &EntryValues) {
    if let Some(s) = v.status {
        e.status = convert::to_remote_status(s);
    }
    e.progress.count = v.progress;
    if e.media.kind == MediaKind::Manga {
        e.progress.volumes = v.volumes;
    }
    e.score = v.score.and_then(|s| tracker::Score::new(s.to_points()));
    e.format_score = v.score.map(FormatScore::tenths);
    e.details.started = v.started.map(to_partial);
    e.details.completed = v.completed.map(to_partial);
    e.details.repeat = v.repeat;
    e.details.notes = (!v.notes.is_empty()).then(|| v.notes.clone());
    e.details.private = v.private;
    e.hidden_from_status_lists = v.hidden;
    e.custom_lists = v.lists.iter().cloned().collect();
}

/// The work's facts, from its entry.
#[must_use]
pub fn facts_of(e: &ListEntry) -> WorkFacts {
    let manga = e.media.kind == MediaKind::Manga;
    WorkFacts {
        total: if manga {
            e.media.chapters
        } else {
            e.media.episodes
        },
        volumes: if manga { e.media.volumes } else { None },
        manga,
    }
}

/// One work's edits, in the order they apply: the worker's queue, then
/// the requests not handled yet.
fn edits_for(state: &EntryState, key: WorkKey) -> Vec<Unanswered> {
    let ek = entry_key(key);
    let mut out: Vec<Unanswered> = state
        .edits
        .edits
        .iter()
        .filter(|e| e.key == ek)
        .map(|e| match (&e.field, &e.value) {
            (EntryField::Delete, _) => Unanswered::Delete(e.not_before.unwrap_or_default()),
            (EntryField::Favourite, FieldValue::Flag(b)) => Unanswered::Favourite(*b),
            (f, v) => Unanswered::Set(f.clone(), v.clone()),
        })
        .collect();
    out.extend(
        state
            .unanswered
            .iter()
            .filter(|(_, k, _)| *k == key)
            .map(|(_, _, u)| u.clone()),
    );
    out
}

/// What the edits `pending` make of `values`: the values, the fields
/// they touch, the removal's deadline and the favourite asked for.
fn lay_over(
    values: &mut EntryValues,
    pending: &[Unanswered],
) -> (BTreeSet<EntryField>, Option<Timestamp>, Option<bool>) {
    let mut fields = BTreeSet::new();
    let mut deleting = None;
    let mut favourite = None;
    for p in pending {
        match p {
            Unanswered::Set(f, v) => {
                if let Some(c) = EntryChange::from_parts(f, v) {
                    values.apply(&c);
                    fields.insert(f.clone());
                }
            }
            Unanswered::Delete(at) => deleting = Some(*at),
            Unanswered::Undo => deleting = None,
            Unanswered::Favourite(b) => favourite = Some(*b),
        }
    }
    (fields, deleting, favourite)
}

/// `raw` with every queued edit of `state` laid over its entries: what
/// the screens show. An entry whose removal is queued is left out.
#[must_use]
pub(crate) fn overlay(raw: &RemoteSnapshot, state: &EntryState) -> RemoteSnapshot {
    let format = state.edits.score_format;
    let mut out = raw.clone();
    if state.edits.edits.is_empty() && state.unanswered.is_empty() {
        return out;
    }
    out.entries.retain_mut(|e| {
        let key = WorkKey {
            kind: e.media.kind,
            id: e.media.id,
        };
        let pending = edits_for(state, key);
        if pending.is_empty() {
            return true;
        }
        let mut v = values_of(e, format);
        let (fields, deleting, _) = lay_over(&mut v, &pending);
        if deleting.is_some() {
            return false;
        }
        if !fields.is_empty() {
            write_values(e, &v);
        }
        true
    });
    out
}

/// Today's local date.
fn today() -> Option<FuzzyDate> {
    let t = jiff::Timestamp::try_from(SystemTime::now()).ok()?;
    let d = t.to_zoned(jiff::tz::TimeZone::system()).date();
    FuzzyDate::ymd(
        u16::try_from(d.year()).ok()?,
        u8::try_from(d.month()).ok()?,
        u8::try_from(d.day()).ok()?,
    )
    .ok()
}

impl Services {
    /// The user's entry for `key` as the work page shows it, queued edits
    /// included; `None` when no lists of the account signed in are shown
    /// (signed out, or before the first read).
    #[must_use]
    pub fn entry_view(&self, key: WorkKey) -> Option<EntryView> {
        let owner = self.shown_owner()?;
        let state = &self.entry_state;
        let format = state
            .edits
            .score_format
            .filter(|_| state.edits.owner == Some(owner));
        let raw = state
            .raw
            .entries
            .iter()
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .or_else(|| self.adding.get(&key));
        let mut values = raw.map_or_else(EntryValues::default, |e| values_of(e, format));
        let pending = edits_for(state, key);
        let (fields, deleting, _) = lay_over(&mut values, &pending);
        let conflicts: Vec<EntryConflict> = state
            .edits
            .conflicts
            .iter()
            .filter(|c| c.key == entry_key(key))
            .cloned()
            .collect();
        let sync = if !conflicts.is_empty() {
            EntrySync::NeedsYou
        } else if !pending.is_empty() {
            EntrySync::Waiting {
                offline: self.network() == super::activity::Network::Offline,
            }
        } else {
            EntrySync::Synced {
                at: raw.and_then(|e| e.updated_at),
            }
        };
        Some(EntryView {
            key,
            listed: raw.is_some(),
            values,
            pending: fields,
            facts: raw.map_or_else(WorkFacts::default, facts_of),
            format,
            lists: self
                .remote
                .custom_lists
                .get(&key.kind)
                .cloned()
                .unwrap_or_default(),
            deleting: deleting.map(convert::to_system_time),
            sync,
            conflicts,
        })
    }

    /// The account whose lists are shown, when they are the signed-in
    /// account's, or the kept lists of the account on record while its
    /// token waits to be checked (offline at start).
    fn shown_owner(&self) -> Option<UserId> {
        let owner = self.remote.owner?;
        match self.account() {
            Some(a) if a == owner => Some(owner),
            Some(_) => None,
            None => (self.status.session == session::SessionState::Unverified).then_some(owner),
        }
    }

    /// Whether the entry of `key` can be edited now, and for whose lists.
    ///
    /// # Errors
    ///
    /// [`EditBlocked`].
    pub fn can_edit(&self, key: WorkKey) -> Result<UserId, EditBlocked> {
        let owner = self.can_favourite(key)?;
        let view = self.entry_view(key).ok_or(EditBlocked::Unconfirmed)?;
        if view.deleting.is_some() {
            return Err(EditBlocked::Deleting);
        }
        if !view.listed {
            return Err(EditBlocked::NotListed);
        }
        Ok(owner)
    }

    /// Whether the favourite of `key` can be set now: as
    /// [`Services::can_edit`], without needing an entry.
    ///
    /// # Errors
    ///
    /// [`EditBlocked`], never [`EditBlocked::NotListed`] or
    /// [`EditBlocked::Deleting`].
    pub fn can_favourite(&self, key: WorkKey) -> Result<UserId, EditBlocked> {
        let caps = self.tracker.as_ref().map(|t| t.capabilities());
        if self.sync.is_none() || !caps.is_some_and(|c| c.edit_entries) {
            return Err(EditBlocked::Unavailable);
        }
        let Some(owner) = self.shown_owner() else {
            return Err(match self.status.session {
                session::SessionState::Unverified | session::SessionState::Unknown => {
                    EditBlocked::Unconfirmed
                }
                _ => EditBlocked::SignedOut,
            });
        };
        // A work the account may not see is never edited: the entry's
        // own flag, else the work page's, must say it is safe.
        let adult_ok = self
            .session
            .get(SystemTime::now())
            .is_some_and(|s| s.viewer.display_adult == Some(true));
        let safe = self
            .entry_state
            .raw
            .entries
            .iter()
            .chain(self.adding.values())
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .map(|e| e.media.is_adult == Some(false));
        if !adult_ok && safe != Some(true) && !self.known_safe.contains(&key) {
            return Err(EditBlocked::Hidden);
        }
        Ok(owner)
    }

    /// Notes that the work page read `media`: when it is not adult, an
    /// unlisted work can be favourited ([`Services::can_favourite`]); its
    /// title names it in [`Services::work_title`].
    pub fn note_work(&mut self, media: &tracker::Media) {
        let key = WorkKey {
            kind: media.kind,
            id: media.id,
        };
        if media.is_adult == Some(false) {
            self.known_safe.insert(key);
        }
        self.known_titles.insert(key, media.title.clone());
    }

    /// Notes the tracker's cover of `key` as a page showed it, for
    /// [`Services::work_cover`], and keeps it with the link of each local
    /// work linked to `key`, so the library shows it after a restart too,
    /// with the entry off the lists.
    pub fn note_cover(&mut self, key: WorkKey, cover: Option<tracker::ImageUrl>, cx: &gpui::App) {
        if let Some(url) = &cover {
            self.keep_link_cover(key, url, cx);
        }
        match cover {
            Some(url) => {
                self.known_covers.insert(key, url);
            }
            None => {
                self.known_covers.remove(&key);
            }
        }
    }

    /// Writes `url` as the cover kept with the link of each local work
    /// linked to `key` that does not keep it yet, off the UI thread. The
    /// lists' cover of the entry wins: with one, a pass keeps that, and
    /// a page's own pick, which may differ, is not written over it, so
    /// visits and passes do not keep rewriting it.
    fn keep_link_cover(&self, key: WorkKey, url: &tracker::ImageUrl, cx: &gpui::App) {
        let (Some(store), Some(tracker)) = (self.store.clone(), self.tracker_key.clone()) else {
            return;
        };
        let listed_cover = self
            .remote
            .entries
            .iter()
            .any(|e| e.media.kind == key.kind && e.media.id == key.id && e.cover.is_some());
        if listed_cover {
            return;
        }
        let remote = convert::to_domain_remote(key.id);
        let covers: Vec<_> = self
            .local()
            .works
            .iter()
            .filter(|w| {
                convert::to_remote_kind(w.work.kind) == key.kind
                    && w.link.as_ref().is_some_and(|l| l.remote_id == remote)
                    && w.link_cover.as_ref() != Some(url)
            })
            .map(|w| (w.work.id, remote.clone(), Some(url.as_str().to_owned())))
            .collect();
        if covers.is_empty() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = store.set_link_covers(&tracker, covers) {
                    tracing::warn!("cannot keep the tracker's cover with its link: {e}");
                }
            })
            .detach();
    }

    /// The tracker's cover of `key`: from the lists, a work being added,
    /// or a page read this session.
    #[must_use]
    pub fn work_cover(&self, key: WorkKey) -> Option<tracker::ImageUrl> {
        self.remote
            .entries
            .iter()
            .chain(self.adding.values())
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .and_then(|e| e.cover.clone())
            .or_else(|| self.known_covers.get(&key).cloned())
    }

    /// Where the cover of a download's work comes from, by the rule every
    /// cover follows ([`crate::ui::cover::sources`]): the tracker's cover
    /// of the entry it was picked for (`remote`), then the first page of
    /// the local work linked to that entry or the one it was placed into
    /// (`work`). Either may be missing.
    #[must_use]
    pub fn download_cover(
        &self,
        remote: Option<WorkKey>,
        work: Option<domain::ids::WorkId>,
    ) -> (Option<std::path::PathBuf>, Option<tracker::ImageUrl>) {
        self.download_covers(&[(remote, work)])
            .pop()
            .unwrap_or_default()
    }

    /// [`Services::download_cover`] of each pick, reading the library
    /// once for all of them: a lookup builds every item of both tabs, too
    /// costly to run twice per download on every frame of the popover.
    #[must_use]
    pub fn download_covers(
        &self,
        picks: &[(Option<WorkKey>, Option<domain::ids::WorkId>)],
    ) -> Vec<(Option<std::path::PathBuf>, Option<tracker::ImageUrl>)> {
        use crate::nav::{MediaKind, WorkKey as Key};
        let items: Vec<super::library::Item> = if picks.iter().any(|p| *p != (None, None)) {
            MediaKind::ALL
                .into_iter()
                .flat_map(|tab| super::library::items(self.local(), self.remote(), tab))
                .collect()
        } else {
            Vec::new()
        };
        // As [`super::library::find`] matches a key.
        let find = |key: Key| {
            items
                .iter()
                .find(|i| i.key == key || matches!(key, Key::Remote(r) if i.remote == Some(r)))
        };
        picks
            .iter()
            .map(|&(remote, work)| {
                let by_entry = remote.and_then(|key| find(Key::Remote(key)));
                let by_work = work.and_then(|id| find(Key::Local(id)));
                let url = remote
                    .and_then(|key| self.work_cover(key))
                    .or_else(|| by_work.and_then(|i| i.tracker_cover().cloned()))
                    .or_else(|| by_entry.and_then(|i| i.tracker_cover().cloned()));
                let file = by_work
                    .and_then(|i| i.cover.clone())
                    .or_else(|| by_entry.and_then(|i| i.cover.clone()));
                (file, url)
            })
            .collect()
    }

    /// The title of `key` in the user's language: from the lists, a work
    /// being added, or a page read this session.
    #[must_use]
    pub fn work_title(&self, key: WorkKey) -> Option<String> {
        let language = self.title_language();
        self.remote
            .entries
            .iter()
            .chain(self.adding.values())
            .find(|e| e.media.kind == key.kind && e.media.id == key.id)
            .map(|e| &e.media.title)
            .or_else(|| self.known_titles.get(&key))
            .and_then(|t| t.preferred_in(language))
            .map(str::to_owned)
    }

    /// Changes one field of the entry of `key`, with its side effects
    /// (`domain::entry::with_side_effects`): it shows at once and goes
    /// through the outbox. Refused at once, with nothing queued, when
    /// [`Services::can_edit`] or the value's check says no.
    ///
    /// # Errors
    ///
    /// [`Refused::Invalid`] for a value the entry cannot take,
    /// [`Refused::SignedOut`] when it cannot be edited now,
    /// [`Refused::Store`] when the worker is gone.
    pub fn edit_entry(
        &mut self,
        key: WorkKey,
        change: &EntryChange,
        cx: &mut Context<Self>,
    ) -> Result<(), Refused> {
        let owner = self.can_edit(key).map_err(Refused::from)?;
        let view = self.entry_view(key).ok_or(Refused::SignedOut)?;
        domain::entry::check(change, view.facts, &view.lists, view.format)
            .map_err(Refused::Invalid)?;
        let today = today().ok_or(Refused::Store)?;
        if view.values.get(&change.field()) == change.value() {
            return Ok(());
        }
        let effects: Vec<EntryChange> =
            domain::entry::with_side_effects(change, &view.values, view.facts, today)
                .into_iter()
                .skip(1)
                .filter(|c| view.values.get(&c.field()) != c.value())
                .collect();
        let shown = std::iter::once(change)
            .chain(&effects)
            .map(|c| Unanswered::Set(c.field(), c.value()))
            .collect();
        let request = EntryRequest::Edit {
            change: change.clone(),
            effects,
        };
        self.request(owner, key, request, shown, cx)
    }

    /// Queues the removal of the entry of `key`: it leaves the lists at
    /// once, and is sent after [`UNDO_WINDOW`] unless
    /// [`Services::undo_delete`] takes it back. Returns when the window
    /// ends.
    ///
    /// # Errors
    ///
    /// As [`Services::edit_entry`].
    pub fn delete_entry(
        &mut self,
        key: WorkKey,
        cx: &mut Context<Self>,
    ) -> Result<SystemTime, Refused> {
        let owner = self.can_edit(key).map_err(Refused::from)?;
        let until = SystemTime::now() + UNDO_WINDOW;
        let not_before = Timestamp::from_system_time(until);
        self.request(
            owner,
            key,
            EntryRequest::Delete { not_before },
            vec![Unanswered::Delete(not_before)],
            cx,
        )?;
        Ok(until)
    }

    /// Takes back a queued removal of `key`. The entry shows again at
    /// once; if the worker finds it was sent already, it goes again and
    /// [`Services::edit_refusal`] says [`Refused::TooLate`]. Returns
    /// whether a removal was waiting.
    pub fn undo_delete(&mut self, key: WorkKey, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.entry_view(key) else {
            return false;
        };
        if view.deleting.is_none() {
            return false;
        }
        let Ok(owner) = self.can_favourite(key) else {
            return false;
        };
        self.request(
            owner,
            key,
            EntryRequest::UndoDelete,
            vec![Unanswered::Undo],
            cx,
        )
        .is_ok()
    }

    /// Whether `key` is one of the user's favourites: the one asked for
    /// last, if any, else what the tracker last confirmed in this run,
    /// else `page` (what the work page read).
    #[must_use]
    pub fn favourite(&self, key: WorkKey, page: Option<bool>) -> Option<bool> {
        let (_, _, asked) = lay_over(
            &mut EntryValues::default(),
            &edits_for(&self.entry_state, key),
        );
        asked
            .or_else(|| self.entry_state.edits.favourites.get(&key).copied())
            .or(page)
    }

    /// Makes `key` a favourite, or not; independent of the entry. The
    /// latest wins, and is never asked about.
    ///
    /// # Errors
    ///
    /// As [`Services::edit_entry`], from [`Services::can_favourite`].
    pub fn set_favourite(
        &mut self,
        key: WorkKey,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), Refused> {
        let owner = self.can_favourite(key).map_err(Refused::from)?;
        self.request(
            owner,
            key,
            EntryRequest::Favourite(on),
            vec![Unanswered::Favourite(on)],
            cx,
        )
    }

    /// The account's score format, once a pass has read it.
    #[must_use]
    pub fn score_format(&self) -> Option<ScoreFormat> {
        let owner = self.shown_owner()?;
        let e = &self.entry_state.edits;
        e.score_format.filter(|_| e.owner == Some(owner))
    }

    /// The account's own lists of `kind`, in the tracker's order.
    #[must_use]
    pub fn custom_list_names(&self, kind: MediaKind) -> &[String] {
        self.remote
            .custom_lists
            .get(&kind)
            .map_or(&[], Vec::as_slice)
    }

    /// The entry fields waiting for the user, of the account signed in.
    #[must_use]
    pub fn entry_conflicts(&self) -> &[EntryConflict] {
        if self.shown_owner().is_none() || self.entry_state.edits.owner != self.shown_owner() {
            return &[];
        }
        &self.entry_state.edits.conflicts
    }

    /// Every question waiting for the user: the reading ones
    /// ([`super::sync::SyncStatus::conflicts`]) and the entry ones, for
    /// the activity dot's count.
    #[must_use]
    pub fn conflict_count(&self) -> usize {
        self.status.conflicts.len() + self.entry_conflicts().len()
    }

    /// Settles the entry question `shown` as the user chose: this
    /// device's value goes to the tracker, or the tracker's is kept and
    /// the edit dropped. One that changed since it was shown is not
    /// settled; the worker sends it anew.
    pub fn resolve_entry_conflict(&self, shown: EntryConflict, keep: Keep) {
        self.send(Command::ResolveEntryConflict(Box::new(shown), keep));
    }

    /// Why the last edit of `key` did not stay, if one did not.
    #[must_use]
    pub fn edit_refusal(&self, key: WorkKey) -> Option<&EditRefusal> {
        self.entry_state.refusals.get(&key)
    }

    /// Forgets why the last edit of `key` did not stay.
    pub fn dismiss_edit_refusal(&mut self, key: WorkKey, cx: &mut Context<Self>) {
        if self.entry_state.refusals.remove(&key).is_some() {
            cx.emit(Changed::Library);
            cx.notify();
        }
    }

    /// Hands one request to the worker and shows it until the worker
    /// answers.
    fn request(
        &mut self,
        owner: UserId,
        key: WorkKey,
        request: EntryRequest,
        shown: Vec<Unanswered>,
        cx: &mut Context<Self>,
    ) -> Result<(), Refused> {
        self.entry_state.seq += 1;
        let seq = self.entry_state.seq;
        let command = EntryCommand {
            seq,
            owner,
            key,
            request,
        };
        if !self.send(Command::Entry(Box::new(command))) {
            return Err(Refused::Store);
        }
        self.entry_state.refusals.remove(&key);
        for u in shown {
            self.entry_state.unanswered.push((seq, key, u));
        }
        self.relayer();
        cx.emit(Changed::Library);
        cx.notify();
        Ok(())
    }

    /// Lays the edits over the lists again.
    pub(crate) fn relayer(&mut self) {
        self.remote = Arc::new(overlay(&self.entry_state.raw, &self.entry_state));
        self.show_adding();
    }

    /// Takes the worker's entry edits: requests it handled stop showing
    /// on their own, its queue shows instead.
    pub(crate) fn take_entry_edits(&mut self, edits: Arc<EntryEdits>) {
        let handled = edits.handled;
        self.entry_state
            .unanswered
            .retain(|(seq, _, _)| *seq > handled);
        self.entry_state.edits = edits;
        self.relayer();
    }

    /// Takes one refusal from the worker.
    pub(crate) fn take_refusal(&mut self, refusal: EditRefusal) {
        tracing::info!("an entry edit did not stay: {:?}", refusal.why);
        self.entry_state.refusals.insert(refusal.key, refusal);
    }
}

#[cfg(test)]
mod tests;
