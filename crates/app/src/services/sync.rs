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
    collections::{BTreeMap, BTreeSet, HashMap},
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
use sha2::{Digest, Sha256};
use storage::Store;
use tracker::{
    AccessToken, Error, ListEntry, ListOp, MediaKind, PlannedMutation, Progress, RemoteId, Tracker,
    UserId,
    editor::{Applied, ListEditor},
    secret::{StoreError, StoreStatus, Unavailable},
    sync::{self as plan_sync, Input, Limits, LocalEntry, OutboxChange, WorkKey},
    token::Expiry,
};

use super::{
    convert,
    model::RemoteSnapshot,
    session::{self, Opened, Session, SessionState, SharedSession, TokenSource},
};

/// Outbox rows read per pass.
const OUTBOX_BATCH: usize = 200;

/// Failed attempts after which a change the tracker refuses for good is
/// no longer sent. It stays in the outbox, counted as refused.
pub const MAX_ATTEMPTS: u32 = 5;

/// The quiet sidebar line, when there is one to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Changes wait in the outbox.
    Waiting(usize),
    /// The tracker refused changes for good; they are no longer sent.
    Refused(usize),
    /// The tracker refused the token: sign in again.
    SignInExpired,
}

/// The sync state for the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    /// The session.
    pub session: SessionState,
    /// Changes in the outbox that will still be sent.
    pub pending: usize,
    /// Changes the tracker refused [`MAX_ATTEMPTS`] times: kept, not sent.
    pub refused: usize,
    /// The last pass's error, for logs and the settings screen.
    pub last_error: Option<String>,
    /// The user signed out, but the secret store could not remove the
    /// token yet. Until it can, no token is loaded, and the app keeps a
    /// note of it in its settings so a restart does not sign back in.
    pub sign_out_pending: bool,
}

impl SyncStatus {
    /// What the sidebar says: nothing while healthy. An expired sign-in
    /// wins over the rest, because signing in is what sends changes;
    /// refused changes win over waiting ones, because they need a look.
    #[must_use]
    pub fn notice(&self) -> Option<Notice> {
        if self.session == SessionState::Expired {
            Some(Notice::SignInExpired)
        } else if self.refused > 0 {
            Some(Notice::Refused(self.refused))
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
    /// The lists changed since the dry run the user reviewed: nothing
    /// was sent. Review it again.
    Changed,
}

/// A list edit, as the user asks for it. Adding to or removing from a
/// list is turned into the work's full set of lists from a fresh read of
/// its entry, so a list added elsewhere since the last sync is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListEdit {
    /// Make a list.
    Create {
        /// Anime or manga.
        kind: MediaKind,
        /// Its name.
        name: String,
    },
    /// Put a work in one more list.
    Add {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
        /// The list's name.
        list: String,
    },
    /// Take a work out of one list.
    Remove {
        /// Anime or manga.
        kind: MediaKind,
        /// The work.
        media: RemoteId,
        /// The list's name.
        list: String,
    },
}

/// A token's digest, to remember a refused token without keeping it.
type TokenDigest = [u8; 32];

fn digest(token: &AccessToken) -> TokenDigest {
    Sha256::digest(token.expose().as_bytes()).into()
}

/// The engine. Owned by the worker thread.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the sign-out flags are read and set one at a time, each documented"
)]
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
    /// A sign-out whose token the store has not removed yet: retried at
    /// every pass until it works.
    delete_pending: bool,
    /// The sign-out note could not be read: nothing loads, and nothing is
    /// removed, until a later pass reads it.
    note_unread: bool,
    /// A sign-in here could not clear the note: until it is cleared, the
    /// note is this run's own leftover, not another instance's sign-out.
    clear_pending: bool,
    /// The last token the tracker refused: not sent again until another
    /// is stored or the user asks for a sync.
    refused: Option<TokenDigest>,
    backup_dir: PathBuf,
    remote: RemoteSnapshot,
    /// Where the session is published for the catalogue reads.
    shared: SharedSession,
}

/// How a sign-in was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// Where the token went.
    pub stored: StoreStatus,
    /// Whether the database cleared an earlier sign-out note; if not, the
    /// next start signs out again.
    pub kept: bool,
}

/// How a sign-out went. The session ends in every case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignOut {
    /// The secret store removed the token.
    Removed,
    /// The store could not be reached; the token may remain, and is noted
    /// so it never loads. The removal is retried.
    Pending,
    /// No secret service runs, so nothing was stored on this device. A
    /// service that starts later is still asked to remove it.
    NothingStored,
    /// The store could not remove the token and the database could not
    /// note it: the next start will load it again.
    Unnoted,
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
pub(crate) fn normalise(title: &str) -> String {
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
/// title or synonym matches theirs. Never guesses: a work matching two
/// entries, or an entry matched by two works, links nothing, and an entry
/// already linked (in `linked`) is not offered again.
#[must_use]
pub fn auto_link<'a>(
    works: &[(WorkId, library::MediaKind, String)],
    remote: &'a [ListEntry],
    linked: &BTreeSet<WorkKey>,
) -> Vec<(WorkId, &'a ListEntry)> {
    // Every name of every free entry, normalised once.
    let mut by_name: HashMap<(MediaKind, String), BTreeSet<usize>> = HashMap::new();
    for (i, e) in remote.iter().enumerate() {
        let key = WorkKey {
            kind: e.media.kind,
            id: e.media.id,
        };
        if linked.contains(&key) {
            continue;
        }
        let t = &e.media.title;
        for name in [&t.romaji, &t.english, &t.native]
            .into_iter()
            .flatten()
            .chain(&e.media.synonyms)
        {
            let n = normalise(name);
            if !n.is_empty() {
                by_name.entry((e.media.kind, n)).or_default().insert(i);
            }
        }
    }
    let mut picked: BTreeMap<usize, Vec<WorkId>> = BTreeMap::new();
    for (id, kind, title) in works {
        let want = normalise(title);
        if want.is_empty() {
            continue;
        }
        let found = by_name.get(&(convert::to_remote_kind(*kind), want));
        if let Some(&entry) = found.filter(|f| f.len() == 1).and_then(BTreeSet::first) {
            picked.entry(entry).or_default().push(*id);
        }
    }
    picked
        .into_iter()
        .filter(|(_, works)| works.len() == 1)
        .map(|(entry, works)| (works[0], &remote[entry]))
        .collect()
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
        // A sign-out an earlier run could not finish: its token must not
        // load. If the note cannot be read, nothing loads either, but
        // nothing is removed until it says so.
        let (noted, unread) = match store.signed_out(&key) {
            Ok(noted) => (noted, false),
            Err(e) => {
                tracing::error!("cannot read the sign-out note: {e}");
                (false, true)
            }
        };
        Self {
            store,
            tracker,
            key,
            tokens,
            session: None,
            state: SessionState::Unknown,
            signed_out: noted || unread,
            delete_pending: noted,
            note_unread: unread,
            clear_pending: false,
            refused: None,
            backup_dir,
            remote: RemoteSnapshot::default(),
            shared: SharedSession::default(),
        }
    }

    /// Publishes the session to `shared` from now on; see
    /// [`Engine::publish_session`].
    pub fn share_session(&mut self, shared: SharedSession) {
        self.shared = shared;
        self.publish_session();
    }

    /// Writes the session as it is now to the shared handle. Every change
    /// of the session already does, through the engine's one session setter.
    pub fn publish_session(&self) {
        self.shared.set(self.session.clone());
    }

    /// The one place the session changes: the shared copy changes with
    /// it, before any reply or event about the change goes out.
    fn set_session(&mut self, session: Option<Session>) {
        self.session = session;
        self.publish_session();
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
        self.set_session(None);
        self.state = SessionState::Unknown;
        self.refused = None;
        // The user asked for another try: refused changes get one too.
        if let Err(e) = self.store.outbox_reset_attempts(&self.key) {
            tracing::warn!("cannot reset the outbox attempts: {e}");
        }
    }

    /// Keeps a new, already checked token in the secret store and drops
    /// the old session, so the next pass uses it.
    pub fn sign_in(&mut self, token: &AccessToken) -> SignedIn {
        let stored = self.tokens.save(token);
        let kept = self.note_sign_out(false);
        self.clear_pending = !kept;
        self.signed_out = false;
        self.delete_pending = false;
        self.note_unread = false;
        self.reset_session();
        SignedIn { stored, kept }
    }

    /// Reads the sign-out note again before a token is loaded: another
    /// instance may have signed out, or an earlier read may have failed.
    fn reread_note(&mut self) {
        if self.clear_pending {
            if self.note_sign_out(false) {
                self.clear_pending = false;
            }
            return;
        }
        if self.signed_out && !self.note_unread {
            return;
        }
        match self.store.signed_out(&self.key) {
            Ok(true) => {
                self.signed_out = true;
                self.delete_pending = true;
                self.note_unread = false;
            }
            Ok(false) => {
                if self.note_unread {
                    self.signed_out = false;
                    self.note_unread = false;
                }
            }
            Err(e) => {
                tracing::warn!("cannot read the sign-out note: {e}");
                self.signed_out = true;
                self.note_unread = true;
            }
        }
    }

    /// Removes the token from the secret store and ends the session. The
    /// session ends even when the store cannot be reached; the database
    /// notes it first, so a token left behind never loads again.
    pub fn sign_out(&mut self) -> SignOut {
        let noted = self.note_sign_out(true);
        self.clear_pending = false;
        self.note_unread = false;
        let removed = self.delete_token();
        self.signed_out = true;
        self.delete_pending = removed.is_err();
        self.set_session(None);
        self.state = SessionState::SignedOut;
        match removed {
            Ok(()) => {
                self.note_sign_out(false);
                SignOut::Removed
            }
            Err(_) if !noted => SignOut::Unnoted,
            Err(StoreError::Unavailable(Unavailable::NoService)) => SignOut::NothingStored,
            Err(_) => SignOut::Pending,
        }
    }

    /// Notes, or clears, an unfinished sign-out in the database; says
    /// whether it worked.
    fn note_sign_out(&self, pending: bool) -> bool {
        match self.store.set_signed_out(&self.key, pending) {
            Ok(()) => true,
            Err(e) => {
                tracing::error!("cannot note the sign-out: {e}");
                false
            }
        }
    }

    /// Removes the stored token. Done only when a store answered: with no
    /// secret service running there is nothing to ask, but one that
    /// starts later may still hold the token.
    fn delete_token(&mut self) -> Result<(), StoreError> {
        self.tokens.delete()?;
        if self.tokens.persistent() {
            Ok(())
        } else {
            Err(StoreError::Unavailable(Unavailable::NoService))
        }
    }

    /// The sync state as it stands, without a pass.
    #[must_use]
    pub fn current_status(&self) -> SyncStatus {
        self.status(None)
    }

    /// Changes still to send, and changes refused for good.
    fn counts(&self) -> (usize, usize) {
        let rows = self
            .store
            .outbox_dequeue(&self.key, usize::MAX >> 1)
            .unwrap_or_default();
        let refused = rows.iter().filter(|r| r.attempts >= MAX_ATTEMPTS).count();
        (rows.len() - refused, refused)
    }

    fn status(&self, last_error: Option<String>) -> SyncStatus {
        let (pending, refused) = self.counts();
        SyncStatus {
            session: self.state.clone(),
            pending,
            refused,
            last_error,
            sign_out_pending: self.delete_pending,
        }
    }

    /// The session's token was refused: forget the session, and the
    /// token, until another one is stored or the user asks for a sync.
    fn token_refused(&mut self) {
        if let Some(s) = self.session.take() {
            self.refused = Some(digest(&s.token));
        }
        self.set_session(None);
        self.state = SessionState::Expired;
    }

    fn signed_out_report(&self, retry_in: Option<Duration>, error: Option<String>) -> Report {
        Report {
            status: self.status(error),
            retry_in,
            ..Report::default()
        }
    }

    /// Opens the session if there is none yet. `Err` carries the report
    /// to return.
    fn ensure_session(&mut self, now: SystemTime) -> Result<Session, Box<Report>> {
        if let Some(s) = &self.session {
            // A kept session's token can run out while the app is open.
            if !matches!(s.token.expiry(now), Expiry::Expired { .. }) {
                return Ok(s.clone());
            }
            self.set_session(None);
            self.state = SessionState::Expired;
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        self.reread_note();
        if self.signed_out {
            if self.delete_pending && self.delete_token().is_ok() && self.note_sign_out(false) {
                self.delete_pending = false;
            }
            self.state = SessionState::SignedOut;
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        let Some(token) = self.tokens.load() else {
            self.state = SessionState::SignedOut;
            return Err(Box::new(self.signed_out_report(None, None)));
        };
        let token_digest = digest(&token);
        if self.refused == Some(token_digest) {
            self.state = SessionState::Expired;
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        match session::check(token, self.tracker.as_ref(), now) {
            Opened::Ready(s) => {
                self.state = SessionState::SignedIn {
                    name: s.viewer.name.clone(),
                };
                self.refused = None;
                self.set_session(Some(s.clone()));
                Ok(s)
            }
            Opened::Not(state, err) => {
                if err.as_ref().is_some_and(Error::needs_login) {
                    self.refused = Some(token_digest);
                }
                let retry_in = err.as_ref().filter(|e| e.is_transient()).map(retry_after);
                self.state = state;
                Err(Box::new(
                    self.signed_out_report(retry_in, err.map(|e| e.to_string())),
                ))
            }
        }
    }

    /// A failed call: the session is dropped if the token was refused.
    fn failed(&mut self, e: &Error) -> Report {
        if e.needs_login() {
            self.token_refused();
        }
        Report {
            status: self.status(Some(e.to_string())),
            retry_in: (!e.needs_login()).then(|| retry_after(e)),
            ..Report::default()
        }
    }

    fn read_remote(&self, s: &Session) -> Result<RemoteSnapshot, Error> {
        let mut snap = RemoteSnapshot {
            owner: Some(s.viewer.id),
            ..RemoteSnapshot::default()
        };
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
        let mut kinds: BTreeMap<WorkId, library::MediaKind> = BTreeMap::new();
        let mut unlinked = Vec::new();
        for work in store.works(None)? {
            kinds.insert(work.id, work.kind);
            match store.link(work.id, key)? {
                Some(l) => {
                    links.insert(work.id, l);
                }
                None => unlinked.push((work.id, work.kind, work.title)),
            }
        }
        let work_key = |w: &WorkId, l: &TrackerLink| {
            Some(WorkKey {
                kind: convert::to_remote_kind(*kinds.get(w)?),
                id: convert::to_remote_id(&l.remote_id)?,
            })
        };
        let taken: BTreeSet<WorkKey> = links.iter().filter_map(|(w, l)| work_key(w, l)).collect();
        // Progress read before a work was linked is queued once, as it is
        // linked, and before the link is stored: a crash in between leaves
        // a row for an unlinked work, which is harmless, never a link
        // without its catch-up. Later only reading queues updates, so a
        // progress the user lowered on the tracker stays lowered.
        for (work, entry) in auto_link(&unlinked, &remote.entries, &taken) {
            let read = store
                .work_progress(work)?
                .highest_completed
                .map_or(0, domain::library::Number::floor);
            if read > entry.progress.count {
                let update = ProgressUpdate {
                    chapters: read,
                    volumes: None,
                    status: None,
                };
                store.outbox_enqueue(work, key, update, Timestamp::from_system_time(now))?;
            }
            let link = link_from(work, key, entry, now);
            store.set_link(link.clone())?;
            links.insert(work, link);
            links_changed = true;
        }
        let by_work: BTreeMap<WorkId, WorkKey> = links
            .iter()
            .filter_map(|(w, l)| Some((*w, work_key(w, l)?)))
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

        // Changes refused too often still go to the plan, so they settle
        // once the tracker matches them, but they are never pushed.
        let outbox = store.outbox_dequeue(key, OUTBOX_BATCH)?;
        let given_up: BTreeSet<u64> = outbox
            .iter()
            .filter(|o| o.attempts >= MAX_ATTEMPTS)
            .filter_map(|o| u64::try_from(o.id.raw()).ok())
            .collect();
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
            // Given-up changes are planned but never pushed, so they get
            // room of their own: they cannot crowd out the sendable ones.
            Limits {
                max_pushes: Limits::default().max_pushes + given_up.len(),
            },
        );
        let outbox_id =
            |id: &u64| domain::ids::OutboxId::from_raw(i64::try_from(*id).unwrap_or(-1));
        for id in &plan.settled {
            store.outbox_ack(outbox_id(id))?;
        }

        // One push at a time: a change refused for good fails alone and
        // the rest still go; a lost session or a failure that may pass
        // stops the batch, and those rows wait without counting a try.
        let mut stopped_by = None;
        let mut refusal = None;
        let sendable = plan
            .push
            .iter()
            .filter(|p| !p.outbox_ids.iter().any(|id| given_up.contains(id)));
        for push in sendable {
            let sent = plan_sync::push(
                self.tracker.as_ref(),
                &s.token,
                s.viewer.id,
                std::slice::from_ref(push),
            );
            for id in &sent.done {
                store.outbox_ack(outbox_id(id))?;
            }
            for entry in sent.updated {
                remote.upsert(entry);
            }
            match sent.stopped_by {
                None => {}
                Some(e) if e.needs_login() || e.is_transient() => {
                    stopped_by = Some(e);
                    break;
                }
                Some(e) => {
                    tracing::info!("the tracker refused a change: {e}");
                    for id in &sent.remaining {
                        store.outbox_fail(outbox_id(id), &e.to_string())?;
                    }
                    refusal = Some(e);
                }
            }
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
        let (error, retry_in) = match stopped_by {
            Some(e) => {
                let retry = (!e.needs_login()).then(|| retry_after(&e));
                if e.needs_login() {
                    self.token_refused();
                }
                (Some(e.to_string()), retry)
            }
            // A refusal is not retried on a timer: the next pass, from
            // new progress or the user, tries again up to MAX_ATTEMPTS.
            None if !plan.deferred.is_empty() => {
                (refusal.map(|e| e.to_string()), Some(Duration::from_mins(1)))
            }
            None => (refusal.map(|e| e.to_string()), None),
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
    /// was queued. Tests only: the app writes through the free
    /// [`record_progress`] off the worker, then sends
    /// [`super::Command::ProgressSaved`].
    ///
    /// # Errors
    ///
    /// Database errors.
    #[cfg(test)]
    pub fn record_progress(
        &self,
        chapter: ChapterId,
        progress: ChapterProgress,
    ) -> storage::Result<bool> {
        record_progress(&self.store, &self.key, chapter, progress)
    }

    /// The session for a list edit built from lists read for `owner`:
    /// the token must still be that account's.
    fn editor_session(&mut self, owner: UserId, now: SystemTime) -> Result<Session, ListError> {
        let s = self.ensure_session(now).map_err(|_| ListError::SignedOut)?;
        if s.viewer.id != owner {
            return Err(ListError::Tracker(Error::WrongAccount {
                expected: owner.0,
                token_owner: s.viewer.id.0,
            }));
        }
        Ok(s)
    }

    /// The editor's operation for `edit`, from a fresh read of the entry
    /// when the edit adds to or removes from a list.
    fn resolve(&mut self, s: &Session, edit: &ListEdit) -> Result<ListOp, ListError> {
        let (kind, media, list, add) = match edit {
            ListEdit::Create { kind, name } => {
                return Ok(ListOp::CreateList {
                    kind: *kind,
                    name: name.clone(),
                });
            }
            ListEdit::Add { kind, media, list } => (*kind, *media, list, true),
            ListEdit::Remove { kind, media, list } => (*kind, *media, list, false),
        };
        let entry = self
            .tracker
            .entry(&s.token, s.viewer.id, kind, media)
            .map_err(|e| self.list_failed(e))?
            .ok_or(ListError::Tracker(Error::NotFound))?;
        let mut lists = entry.custom_lists;
        if add {
            if !lists.contains(list) {
                lists.push(list.clone());
            }
        } else {
            lists.retain(|l| l != list);
        }
        Ok(ListOp::SetEntryLists { kind, media, lists })
    }

    /// The mutations `edit` would send, for the lists of `owner`.
    ///
    /// # Errors
    ///
    /// [`ListError`].
    pub fn plan_list(
        &mut self,
        edit: &ListEdit,
        owner: UserId,
        now: SystemTime,
    ) -> Result<Vec<PlannedMutation>, ListError> {
        let s = self.editor_session(owner, now)?;
        let op = self.resolve(&s, edit)?;
        let tracker = Arc::clone(&self.tracker);
        let editor = ListEditor::new(tracker.as_ref(), &s.token, s.viewer.id, &self.backup_dir);
        editor.dry_run(&op).map_err(|e| self.list_failed(e))
    }

    /// Applies `edit` through the editor (backup first), if it still comes
    /// to exactly the `reviewed` mutations, and returns the lists as they
    /// are after it.
    ///
    /// # Errors
    ///
    /// [`ListError::Changed`] when the dry run now differs from what was
    /// reviewed, and the rest of [`ListError`].
    pub fn apply_list(
        &mut self,
        edit: &ListEdit,
        owner: UserId,
        reviewed: &[PlannedMutation],
        now: SystemTime,
    ) -> Result<Arc<RemoteSnapshot>, ListError> {
        let s = self.editor_session(owner, now)?;
        let op = self.resolve(&s, edit)?;
        let tracker = Arc::clone(&self.tracker);
        let editor = ListEditor::new(tracker.as_ref(), &s.token, s.viewer.id, &self.backup_dir);
        let fresh = editor.dry_run(&op).map_err(|e| self.list_failed(e))?;
        if fresh != reviewed {
            return Err(ListError::Changed);
        }
        let applied = editor.apply(&op).map_err(|e| self.list_failed(e))?;
        match (&op, applied) {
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
            self.token_refused();
        }
        ListError::Tracker(e)
    }
}

/// Records progress in a chapter of `store` and, when a work linked to
/// the tracker `key` names rose in progress, queues the update for it.
/// Returns whether an update was queued. A chapter stored as completed
/// stays completed. The reader's writes run it on a background thread
/// ([`super::Services::record_progress`]).
///
/// # Errors
///
/// Database errors.
pub fn record_progress(
    store: &Store,
    key: &TrackerKey,
    chapter: ChapterId,
    progress: ChapterProgress,
) -> storage::Result<bool> {
    // The progress is recorded even if the update cannot be worked out;
    // the work's next link catch-up or reading queues it then.
    let queue = if progress.completed {
        update_for(store, key, chapter).unwrap_or_else(|e| {
            tracing::warn!("cannot work out the tracker update for a chapter: {e}");
            None
        })
    } else {
        None
    };
    // Progress and its update are written in one transaction, so a crash
    // never keeps one without the other.
    let (_, queued) =
        store.record_reading_progress(chapter, progress, queue.map(|u| (key.clone(), u)))?;
    Ok(queued.is_some_and(|q| q.applied))
}

/// The update finishing `chapter` would queue: the work's highest read
/// chapter with this one, if the work is linked and that is above the
/// tracker's progress. Never lower than what the tracker has.
fn update_for(
    store: &Store,
    key: &TrackerKey,
    chapter: ChapterId,
) -> storage::Result<Option<ProgressUpdate>> {
    let Some(ch) = store.chapter(chapter)? else {
        return Ok(None);
    };
    let Some(link) = store.link(ch.work, key)? else {
        return Ok(None);
    };
    let read = store
        .work_progress(ch.work)?
        .highest_completed
        .max(ch.number)
        .map_or(0, domain::library::Number::floor);
    if link.remote_progress.is_some_and(|r| r >= read) {
        return Ok(None);
    }
    Ok(Some(ProgressUpdate {
        chapters: read,
        volumes: None,
        status: None,
    }))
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
