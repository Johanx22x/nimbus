// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sync engine: one synchronous pass of "read the lists, link, plan,
//! push, apply", and the list edits, for the worker thread to run.
//!
//! A pass:
//!
//! 1. Opens the session once: token from the [`TokenSource`], account
//!    from the tracker. Without one, changes stay in the outbox.
//! 2. Reads both lists (one request each) and the custom list names.
//! 3. Links local works to entries whose title matches exactly one entry
//!    of the same kind ([`auto_link`]); no catalogue search.
//! 4. Plans with [`tracker::sync::plan`] and pushes with
//!    [`tracker::sync::push`]: the tracker crate owns the rules, and its
//!    HTTP client owns the rate limiter.
//! 5. Settles the outbox: done and already-satisfied rows are
//!    acknowledged, the rest stay, failed ones record the error.
//! 6. Mirrors status, score and progress of linked entries into their
//!    links, so the library shows the tracker's state offline too.
//!
//! Errors never lose a change: an outbox row is only removed once the
//! tracker has it.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use domain::{
    ids::{ChapterId, WorkId},
    library,
    outbox::ProgressUpdate,
    progress::ChapterProgress,
    time::Timestamp,
    tracker::{TrackerKey, TrackerLink},
};
use storage::Store;
use tracker::{
    AccessToken, Error, ListEntry, ListOp, MediaKind, PlannedMutation, Progress, Tracker,
    editor::{Applied, ListEditor},
    secret::{StoreError, StoreStatus},
    sync::{self as plan_sync, Input, Limits, LocalEntry, OutboxChange, WorkKey},
};

use super::{
    convert,
    model::RemoteSnapshot,
    session::{self, Opened, Session, SessionState, TokenSource},
};

/// Outbox rows read per pass.
const OUTBOX_BATCH: usize = 200;

/// The quiet sidebar line, when there is one to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Changes wait in the outbox.
    Waiting(usize),
    /// The tracker refused the token: sign in again.
    SignInExpired,
}

/// The sync state for the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    /// The session.
    pub session: SessionState,
    /// Changes in the outbox.
    pub pending: usize,
    /// The last pass's error, for logs and the settings screen.
    pub last_error: Option<String>,
}

impl SyncStatus {
    /// What the sidebar says: nothing while healthy. An expired sign-in
    /// wins over waiting changes, because signing in is what sends them.
    #[must_use]
    pub fn notice(&self) -> Option<Notice> {
        if self.session == SessionState::Expired {
            Some(Notice::SignInExpired)
        } else if self.pending > 0 {
            Some(Notice::Waiting(self.pending))
        } else {
            None
        }
    }
}

/// What one pass did.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// The state after it.
    pub status: SyncStatus,
    /// The lists, when they were read.
    pub remote: Option<Arc<RemoteSnapshot>>,
    /// Whether links changed, so the local snapshot is stale.
    pub links_changed: bool,
    /// When to try again, after a failure that may pass.
    pub retry_in: Option<Duration>,
}

/// Why a list edit did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    /// No usable session.
    SignedOut,
    /// The tracker, the backup or a safety check refused it.
    Tracker(Error),
}

/// The engine. Owned by the worker thread.
pub struct Engine {
    store: Store,
    tracker: Arc<dyn Tracker>,
    key: TrackerKey,
    tokens: Box<dyn TokenSource>,
    session: Option<Session>,
    state: SessionState,
    /// The user signed out: no token is loaded until the next sign-in,
    /// even if the store could not remove the old one.
    signed_out: bool,
    backup_dir: PathBuf,
    remote: RemoteSnapshot,
}

/// The tracker key storage uses for a tracker.
///
/// # Panics
///
/// If the adapter's id is not a valid key; adapter ids are constants.
#[must_use]
pub fn tracker_key(tracker: &dyn Tracker) -> TrackerKey {
    TrackerKey::new(tracker.id()).expect("adapter ids are valid tracker keys")
}

/// A title in the form titles are compared in: lowercase letters and
/// digits of any script, single spaces.
fn normalise(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Pairs unlinked local works with list entries of the same kind whose
/// title or synonym matches theirs, when exactly one entry matches. Never
/// guesses: two candidates, or none, leave the work unlinked.
#[must_use]
pub fn auto_link<'a>(
    works: &[(WorkId, library::MediaKind, String)],
    remote: &'a [ListEntry],
) -> Vec<(WorkId, &'a ListEntry)> {
    let mut out = Vec::new();
    for (id, kind, title) in works {
        let want = normalise(title);
        if want.is_empty() {
            continue;
        }
        let kind = convert::to_remote_kind(*kind);
        let mut found = remote.iter().filter(|e| {
            let t = &e.media.title;
            e.media.kind == kind
                && [&t.romaji, &t.english, &t.native]
                    .into_iter()
                    .flatten()
                    .chain(&e.media.synonyms)
                    .any(|n| normalise(n) == want)
        });
        if let (Some(entry), None) = (found.next(), found.next()) {
            out.push((*id, entry));
        }
    }
    out
}

fn link_from(work: WorkId, key: &TrackerKey, entry: &ListEntry, now: SystemTime) -> TrackerLink {
    TrackerLink {
        work,
        tracker: key.clone(),
        remote_id: convert::to_domain_remote(entry.media.id),
        status: Some(convert::to_domain_status(entry.status)),
        score: entry.score.and_then(convert::to_domain_score),
        remote_progress: Some(entry.progress.count),
        synced_at: Some(Timestamp::from_system_time(now)),
    }
}

/// Whether two links say the same, ignoring when they were synced.
fn same_state(a: &TrackerLink, b: &TrackerLink) -> bool {
    (&a.remote_id, a.status, a.score, a.remote_progress)
        == (&b.remote_id, b.status, b.score, b.remote_progress)
}

impl Engine {
    /// An engine over `store` and `tracker`. List edits keep their
    /// backups in `backup_dir`.
    pub fn new(
        store: Store,
        tracker: Arc<dyn Tracker>,
        tokens: Box<dyn TokenSource>,
        backup_dir: PathBuf,
    ) -> Self {
        let key = tracker_key(tracker.as_ref());
        Self {
            store,
            tracker,
            key,
            tokens,
            session: None,
            state: SessionState::Unknown,
            signed_out: false,
            backup_dir,
            remote: RemoteSnapshot::default(),
        }
    }

    /// The storage key of the tracker.
    #[must_use]
    pub fn key(&self) -> &TrackerKey {
        &self.key
    }

    /// The store.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Forgets the session, so the next pass loads the token again, e.g.
    /// after a new sign-in.
    pub fn reset_session(&mut self) {
        self.session = None;
        self.state = SessionState::Unknown;
    }

    /// Keeps a new, already checked token in the secret store and drops
    /// the old session, so the next pass uses it.
    pub fn sign_in(&mut self, token: &AccessToken) -> StoreStatus {
        let status = self.tokens.save(token);
        self.signed_out = false;
        self.reset_session();
        status
    }

    /// Removes the token from the secret store and ends the session. The
    /// session ends even when the store cannot be reached.
    ///
    /// # Errors
    ///
    /// When a stored token may remain; see [`TokenSource::delete`].
    pub fn sign_out(&mut self) -> Result<(), StoreError> {
        let removed = self.tokens.delete();
        self.signed_out = true;
        self.session = None;
        self.state = SessionState::SignedOut;
        removed
    }

    /// The sync state as it stands, without a pass.
    #[must_use]
    pub fn current_status(&self) -> SyncStatus {
        self.status(None)
    }

    fn pending(&self) -> usize {
        self.store
            .outbox_dequeue(&self.key, usize::MAX >> 1)
            .map_or(0, |v| v.len())
    }

    fn status(&self, last_error: Option<String>) -> SyncStatus {
        SyncStatus {
            session: self.state.clone(),
            pending: self.pending(),
            last_error,
        }
    }

    /// Opens the session if there is none yet. `Err` carries the report
    /// to return.
    fn ensure_session(&mut self, now: SystemTime) -> Result<Session, Box<Report>> {
        if let Some(s) = &self.session {
            return Ok(s.clone());
        }
        if self.signed_out {
            self.state = SessionState::SignedOut;
            return Err(Box::new(Report {
                status: self.status(None),
                ..Report::default()
            }));
        }
        match session::open(self.tokens.as_mut(), self.tracker.as_ref(), now) {
            Opened::Ready(s) => {
                self.state = SessionState::SignedIn {
                    name: s.viewer.name.clone(),
                };
                self.session = Some(s.clone());
                Ok(s)
            }
            Opened::Not(state, err) => {
                let retry_in = err.as_ref().filter(|e| e.is_transient()).map(retry_after);
                self.state = state;
                Err(Box::new(Report {
                    status: self.status(err.map(|e| e.to_string())),
                    retry_in,
                    ..Report::default()
                }))
            }
        }
    }

    /// A failed call: the session is dropped if the token was refused.
    fn failed(&mut self, e: &Error) -> Report {
        if e.needs_login() {
            self.session = None;
            self.state = SessionState::Expired;
        }
        Report {
            status: self.status(Some(e.to_string())),
            retry_in: (!e.needs_login()).then(|| retry_after(e)),
            ..Report::default()
        }
    }

    fn read_remote(&self, s: &Session) -> Result<RemoteSnapshot, Error> {
        let mut snap = RemoteSnapshot::default();
        let lists = self.tracker.capabilities().custom_lists;
        for kind in [MediaKind::Anime, MediaKind::Manga] {
            snap.entries
                .extend(self.tracker.list(&s.token, s.viewer.id, kind)?);
            if lists {
                let names = self.tracker.custom_lists(&s.token, kind)?;
                snap.custom_lists.insert(kind, names);
            }
        }
        Ok(snap)
    }

    /// Runs one pass.
    pub fn cycle(&mut self, now: SystemTime) -> Report {
        let s = match self.ensure_session(now) {
            Ok(s) => s,
            Err(report) => return *report,
        };
        let remote = match self.read_remote(&s) {
            Ok(r) => r,
            Err(e) => return self.failed(&e),
        };
        match self.reconcile(&s, remote, now) {
            Ok(report) => report,
            Err(e) => {
                tracing::warn!("sync could not use the library database: {e}");
                Report {
                    status: self.status(Some(e.to_string())),
                    retry_in: Some(Duration::from_mins(1)),
                    ..Report::default()
                }
            }
        }
    }

    /// Links, plans, pushes and applies, given fresh lists.
    #[allow(clippy::too_many_lines)] // One pass, in the order it runs, reads best whole.
    fn reconcile(
        &mut self,
        s: &Session,
        mut remote: RemoteSnapshot,
        now: SystemTime,
    ) -> storage::Result<Report> {
        let store = &self.store;
        let key = &self.key;
        let mut links_changed = false;

        // Links of every local work, after linking new ones.
        let mut links: BTreeMap<WorkId, TrackerLink> = BTreeMap::new();
        let mut unlinked = Vec::new();
        for work in store.works(None)? {
            match store.link(work.id, key)? {
                Some(l) => {
                    links.insert(work.id, l);
                }
                None => unlinked.push((work.id, work.kind, work.title)),
            }
        }
        for (work, entry) in auto_link(&unlinked, &remote.entries) {
            let link = link_from(work, key, entry, now);
            store.set_link(link.clone())?;
            links.insert(work, link);
            links_changed = true;
        }

        let by_work: BTreeMap<WorkId, WorkKey> = links
            .iter()
            .filter_map(|(w, l)| {
                let id = convert::to_remote_id(&l.remote_id)?;
                let kind = store.work(*w).ok().flatten()?.kind;
                Some((
                    *w,
                    WorkKey {
                        kind: convert::to_remote_kind(kind),
                        id,
                    },
                ))
            })
            .collect();

        let mut local = Vec::new();
        for (work, wk) in &by_work {
            let link = &links[work];
            let read = store
                .work_progress(*work)?
                .highest_completed
                .map_or(0, domain::library::Number::floor);
            local.push(LocalEntry {
                key: *wk,
                progress: Progress {
                    count: read.max(link.remote_progress.unwrap_or(0)),
                    volumes: 0,
                },
                status: link.status.map(convert::to_remote_status),
                status_changed_at: link.synced_at.map(convert::to_system_time),
            });
        }

        let outbox = store.outbox_dequeue(key, OUTBOX_BATCH)?;
        let changes: Vec<OutboxChange> = outbox
            .iter()
            .filter_map(|o| {
                let wk = by_work.get(&o.work)?;
                Some(OutboxChange {
                    outbox_id: u64::try_from(o.id.raw()).ok()?,
                    key: *wk,
                    progress: Progress {
                        count: o.update.chapters,
                        volumes: o.update.volumes.unwrap_or(0),
                    },
                    status: o.update.status.map(convert::to_remote_status),
                    changed_at: convert::to_system_time(o.enqueued_at),
                })
            })
            .collect();

        let plan = plan_sync::plan(
            Input {
                kinds: &[MediaKind::Anime, MediaKind::Manga],
                outbox: &changes,
                local: &local,
                remote: &remote.entries,
            },
            Limits::default(),
        );
        let report = plan_sync::push(self.tracker.as_ref(), &s.token, s.viewer.id, &plan.push);

        let outbox_id =
            |id: &u64| domain::ids::OutboxId::from_raw(i64::try_from(*id).unwrap_or(-1));
        for id in plan.settled.iter().chain(&report.done) {
            store.outbox_ack(outbox_id(id))?;
        }
        if let Some(e) = &report.stopped_by {
            for id in &report.remaining {
                store.outbox_fail(outbox_id(id), &e.to_string())?;
            }
        }
        for entry in &report.updated {
            remote.upsert(entry.clone());
        }

        // Mirror the tracker's state into the links of linked works.
        let entries: BTreeMap<WorkKey, &ListEntry> = remote
            .entries
            .iter()
            .map(|e| {
                (
                    WorkKey {
                        kind: e.media.kind,
                        id: e.media.id,
                    },
                    e,
                )
            })
            .collect();
        for (work, wk) in &by_work {
            if let Some(entry) = entries.get(wk) {
                let fresh = link_from(*work, key, entry, now);
                if !same_state(&fresh, &links[work]) {
                    store.set_link(fresh)?;
                    links_changed = true;
                }
            }
        }

        self.remote = remote;
        let (error, retry_in) = match report.stopped_by {
            Some(e) => {
                let retry = (!e.needs_login()).then(|| retry_after(&e));
                if e.needs_login() {
                    self.session = None;
                    self.state = SessionState::Expired;
                }
                (Some(e.to_string()), retry)
            }
            None if !plan.deferred.is_empty() => (None, Some(Duration::from_secs(60))),
            None => (None, None),
        };
        Ok(Report {
            status: self.status(error),
            remote: Some(Arc::new(self.remote.clone())),
            links_changed,
            retry_in,
        })
    }

    /// Records progress in a chapter and, when a linked work's progress
    /// rose, queues the update for the tracker. Returns whether an update
    /// was queued, so the caller can schedule a pass.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn record_progress(
        &self,
        chapter: ChapterId,
        progress: ChapterProgress,
    ) -> storage::Result<bool> {
        let store = &self.store;
        if !store.set_progress(chapter, progress)? || !progress.completed {
            return Ok(false);
        }
        let Some(ch) = store.chapter(chapter)? else {
            return Ok(false);
        };
        let Some(link) = store.link(ch.work, &self.key)? else {
            return Ok(false);
        };
        let read = store
            .work_progress(ch.work)?
            .highest_completed
            .map_or(0, domain::library::Number::floor);
        if link.remote_progress.is_some_and(|r| r >= read) {
            return Ok(false);
        }
        let update = ProgressUpdate {
            chapters: read,
            volumes: None,
            status: None,
        };
        Ok(store
            .outbox_enqueue(ch.work, &self.key, update, progress.updated_at)?
            .applied)
    }

    fn editor_session(&mut self, now: SystemTime) -> Result<Session, ListError> {
        self.ensure_session(now).map_err(|_| ListError::SignedOut)
    }

    /// The mutations `op` would send, after the editor's account check.
    ///
    /// # Errors
    ///
    /// [`ListError`].
    pub fn plan_list(
        &mut self,
        op: &ListOp,
        now: SystemTime,
    ) -> Result<Vec<PlannedMutation>, ListError> {
        let s = self.editor_session(now)?;
        let editor = ListEditor::new(
            self.tracker.as_ref(),
            &s.token,
            s.viewer.id,
            &self.backup_dir,
        );
        editor.dry_run(op).map_err(|e| self.list_failed(e))
    }

    /// Applies `op` through the editor (backup first), and returns the
    /// lists as they are after it.
    ///
    /// # Errors
    ///
    /// [`ListError`].
    pub fn apply_list(
        &mut self,
        op: &ListOp,
        now: SystemTime,
    ) -> Result<Arc<RemoteSnapshot>, ListError> {
        let s = self.editor_session(now)?;
        let editor = ListEditor::new(
            self.tracker.as_ref(),
            &s.token,
            s.viewer.id,
            &self.backup_dir,
        );
        let applied = editor.apply(op).map_err(|e| self.list_failed(e))?;
        match (op, applied) {
            (ListOp::CreateList { kind, .. }, Applied::Names(names)) => {
                self.remote.custom_lists.insert(*kind, names);
            }
            (_, Applied::Entry(entry)) => self.remote.upsert(*entry),
            _ => {}
        }
        Ok(Arc::new(self.remote.clone()))
    }

    fn list_failed(&mut self, e: Error) -> ListError {
        if e.needs_login() {
            self.session = None;
            self.state = SessionState::Expired;
        }
        ListError::Tracker(e)
    }
}

/// How long to wait after a failure that may pass.
fn retry_after(e: &Error) -> Duration {
    match e {
        Error::RateLimited { retry_in: Some(d) } => (*d).min(tracker::limiter::MAX_BACKOFF),
        _ => Duration::from_secs(60),
    }
}

#[cfg(test)]
pub(crate) mod tests;
