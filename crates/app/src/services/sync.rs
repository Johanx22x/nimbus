// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
//!    of the same kind ([`auto_link`]); no catalogue search, and never a
//!    work the user unlinked ([`storage::Store::unlink_by_user`]).
//! 4. Plans with [`tracker::sync::plan`] and pushes with
//!    [`tracker::sync::push`]: the tracker crate owns the rules, and its
//!    HTTP client owns the rate limiter.
//! 5. Settles the outbox: done and already-satisfied rows are
//!    acknowledged, the rest stay, failed ones record the error.
//! 6. Mirrors status, score and progress of linked entries into their
//!    links, so the library shows the tracker's state offline too.
//!
//! Errors never lose a change: an outbox row is only removed once the
//! tracker has it. The one exception is an add to the lists of a work
//! known only on the tracker ([`Engine::queue_add`]): one the tracker
//! refuses is taken back at once, and the screens are told, rather than
//! left in the lists to fail again.
//!
//! The links and the outbox belong to one account (ADR 0007). A session
//! for another account than the one that owns them resets the links and
//! holds the old account's changes for it, and an account that took
//! over counts as read only what it finished after it did.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use domain::{
    conflict::{ConflictBase, ConflictSide, Keep, SyncConflict},
    episode::Season,
    ids::{ChapterId, WorkId},
    library,
    outbox::{OutboxTarget, ProgressUpdate},
    playback::EpisodeProgress,
    progress::ChapterProgress,
    time::Timestamp,
    tracker::{AccountId, Claim, TrackerKey, TrackerLink, TrackerOwner},
    watched,
};
use sha2::{Digest, Sha256};
use storage::{EpisodeRef, Queue, Store};
use tracker::{
    AccessToken, Error, ListEntry, ListOp, MediaKind, PlannedMutation, Progress, RemoteId,
    SeasonChain, Tracker, UserId, Viewer,
    editor::{Applied, ListEditor},
    secret::{StoreError, StoreStatus, Unavailable},
    sync::{self as plan_sync, Base, Conflict, Input, Limits, LocalEntry, OutboxChange, WorkKey},
    token::Expiry,
};

use super::{
    activity::Reach,
    convert, last_lists,
    model::RemoteSnapshot,
    session::{
        self, Opened, Session, SessionState, SharedSession, Signed, SignedInAccount, TokenSource,
    },
};

/// Outbox rows read per pass.
const OUTBOX_BATCH: usize = 200;

/// Failed attempts after which a change the tracker refuses for good is
/// no longer sent. It stays in the outbox, counted as refused.
pub const MAX_ATTEMPTS: u32 = 5;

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
    /// Changes queued for another account than the one that owns the
    /// sync state now: kept, and sent only once that account signs in
    /// again (ADR 0007).
    pub held: usize,
    /// Works both this device and the tracker changed in ways only the
    /// user can settle (ADR 0016), by work. Their changes are held until
    /// then. Only the signed-in account's.
    pub conflicts: Vec<SyncConflict>,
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
    /// Whether its calls reached the tracker, for the one offline signal.
    pub reach: Reach,
    /// Adds the tracker refused, now off the lists.
    pub refused_adds: Vec<AddRefused>,
    /// Entry edits that did not stay, now off the lists.
    pub refused_edits: Vec<super::entry::EditRefusal>,
    /// When a queued removal's undo window ends, for a pass then.
    pub entries_due_in: Option<Duration>,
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

/// A session that ended, for the worker to tell the screens: whatever
/// they show of the account's lists must go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// The account is gone: it signed out, or another one signed in. Not
    /// set when only its token was refused or ran out.
    pub account_gone: bool,
    /// Whether adult works may have been shown under it. When this run
    /// never learned the account's setting, they may have been.
    pub adult: bool,
}

impl Ended {
    fn and(self, other: Self) -> Self {
        Self {
            account_gone: self.account_gone || other.account_gone,
            adult: self.adult || other.adult,
        }
    }
}

/// The account id storage keeps for a tracker account.
///
/// # Panics
///
/// Never: a number always makes a valid id.
#[must_use]
pub fn account_id(user: UserId) -> AccountId {
    AccountId::new(&user.0.to_string()).expect("a number is a valid account id")
}

/// The reading of `work` that counts as `owner`'s, as a chapter count:
/// what the tracker may be told, never more.
///
/// The rule (ADR 0007): reading progress is this device's, but it is
/// only sent to an account when that account read it. The first account
/// on the device reads everything read before it, since nobody else was
/// signed in. An account that took over from another (`since` is set)
/// reads only the chapters finished from that moment on, so the last
/// account's reading never reaches it by itself. `extra` is a chapter
/// being finished now.
fn counted_read(
    store: &Store,
    work: WorkId,
    owner: Option<&TrackerOwner>,
    extra: Option<library::Number>,
) -> storage::Result<u32> {
    let highest = match owner.and_then(|o| o.since) {
        None => store.work_progress(work)?.highest_completed,
        Some(since) => store.highest_completed_since(work, since)?,
    };
    Ok(highest.max(extra).map_or(0, library::Number::floor))
}

/// The progress of `work` that counts as `owner`'s on its linked entry,
/// whose episodes are `total` if known: [`counted_read`] for manga; for
/// anime, the highest watched episode that is the linked entry's by
/// [`watched::Placement::entry_of`] without a season chain, which leaves
/// out episodes past `total`: those are a sequel's, or not real, and are
/// sent, mapped through the chain, only as they are watched
/// ([`record_playback`]).
fn counted_progress(
    store: &Store,
    work: WorkId,
    kind: Option<library::MediaKind>,
    owner: Option<&TrackerOwner>,
    total: Option<u32>,
) -> storage::Result<u32> {
    if kind != Some(library::MediaKind::Anime) {
        return counted_read(store, work, owner, None);
    }
    let placement = watched::Placement {
        linked: (),
        linked_total: total,
        own_season: own_season(store, work)?,
        seasons: None,
    };
    Ok(store
        .watched_episodes(work, owner.and_then(|o| o.since))?
        .iter()
        .filter_map(|e| placement.entry_of(e.season.map(Season::get), episode_number(e)))
        .map(|((), n)| n)
        .max()
        .unwrap_or(0))
}

/// The season every episode of `work` that names one names, if they
/// agree.
fn own_season(store: &Store, work: WorkId) -> storage::Result<Option<u32>> {
    Ok(match store.episode_seasons(work)?.as_slice() {
        [one] => Some(one.get()),
        _ => None,
    })
}

/// An episode's whole number, 0 when its name gave none.
fn episode_number(e: &EpisodeRef) -> u32 {
    e.number.map_or(0, library::Number::floor)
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
    /// Whether the account of the last session opened in this run shows
    /// adult works; `None` before one opens.
    adult: Option<bool>,
    /// A session that ended since the worker last asked.
    ended: Option<Ended>,
    /// Who is signed in, for the progress writes off this thread.
    signed: SignedInAccount,
    /// The lists last kept were sent to the screens at start, before any
    /// session opened: if none opens, they must go.
    warm: bool,
    /// Works added to the lists whose add is still queued, as the lists
    /// show them until the tracker has them: every snapshot sent carries
    /// them ([`Engine::shown`]). They go when the add is sent or refused,
    /// and with the session.
    adds: BTreeMap<WorkKey, ListEntry>,
    /// Entry edits: what the worker knows of the account's settings and
    /// favourites, and the last request handled.
    entries: entries::State,
}

/// A work to add to the user's lists, as its page or card knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListAdd {
    /// The work: id, kind, titles, counts and the adult flag.
    pub media: tracker::Media,
    /// The status to add it with.
    pub status: tracker::ListStatus,
    /// Its cover, for the lists to show until the tracker sends its own.
    pub cover: Option<tracker::ImageUrl>,
    /// Its banner, likewise.
    pub banner: Option<tracker::ImageUrl>,
    /// The account whose lists the user was looking at: the add goes to
    /// that account only.
    pub owner: UserId,
}

impl ListAdd {
    /// The work's key.
    #[must_use]
    pub fn key(&self) -> WorkKey {
        WorkKey {
            kind: self.media.kind,
            id: self.media.id,
        }
    }

    /// The entry the lists show while the add waits: the status, no
    /// progress, no score, no own lists.
    #[must_use]
    pub fn entry(&self) -> ListEntry {
        ListEntry {
            entry_id: None,
            media: self.media.clone(),
            status: self.status,
            progress: Progress::default(),
            score: None,
            format_score: None,
            updated_at: None,
            custom_lists: Vec::new(),
            hidden_from_status_lists: false,
            details: tracker::EntryDetails::default(),
            cover: self.cover.clone(),
            // Cards and work pages carry no cover colour: the tracker's
            // own entry brings it with the next pass.
            cover_color: None,
            banner: self.banner.clone(),
        }
    }
}

/// Why an add was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddError {
    /// Nobody is signed in, or a sign-in is under way.
    SignedOut,
    /// The account signed in is not the one whose lists were shown.
    WrongAccount,
    /// The work is adult, or not known not to be, and the account does
    /// not show adult works.
    Hidden,
    /// The database could not queue it.
    Store,
}

/// An add the tracker refused: it was taken off the lists again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRefused {
    /// The work.
    pub key: WorkKey,
    /// The tracker's error, for the logs.
    pub error: String,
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

/// A sign-in refused: the database could not record that the sync state
/// is the new account's, so no token was kept and nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignInRefused;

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

/// Whether `link` mirrors anything of its entry: a sync saw it.
fn mirrors_something(link: &TrackerLink) -> bool {
    link.status.is_some() || link.remote_progress.is_some()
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
        // Whether an account was signed in when the last run stopped: if
        // not, nobody is until a session opens, whatever token is kept.
        // A removal whose undo window was still open when the app last
        // closed is cancelled: nothing is removed without its window
        // running out while the app is open.
        match store.entry_removals_cancel_unarmed(&key) {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} removals were cancelled at start"),
            Err(e) => tracing::warn!("cannot cancel the removals left from the last run: {e}"),
        }
        let open = store.tracker_session_open(&key).unwrap_or_else(|e| {
            tracing::error!("cannot read whether a session is open: {e}");
            false
        });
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
            adult: None,
            ended: None,
            signed: {
                let signed = SignedInAccount::default();
                if noted || unread || !open {
                    signed.set(Signed::Nobody);
                }
                signed
            },
            warm: false,
            adds: BTreeMap::new(),
            entries: entries::State::default(),
        }
    }

    /// The lists the last pass kept, for the screens to show at start
    /// before the tracker answers (ADR 0016). Only while an account is
    /// on record as signed in, and only that account's: never another's.
    /// The first pass replaces them, or drops them if no session opens.
    pub fn warm_start(&mut self) -> Option<Arc<RemoteSnapshot>> {
        if !matches!(self.signed.get(), Signed::OnRecord | Signed::Account(_)) || self.signed_out {
            return None;
        }
        let lists = self.last_lists()?;
        self.remote = lists;
        self.warm = true;
        Some(Arc::new(self.shown()))
    }

    /// The lists kept for the owner on record, decoded.
    fn last_lists(&self) -> Option<RemoteSnapshot> {
        let (owner, text) = self
            .store
            .remote_lists(&self.key)
            .inspect_err(|e| tracing::warn!("cannot read the lists last seen: {e}"))
            .ok()??;
        let user = UserId(owner.as_str().parse().ok()?);
        Some(last_lists::decode(&text, user, self.tracker.image_hosts()))
    }

    /// The lists shown at start belonged to a session that did not open.
    fn drop_warm(&mut self, account_gone: bool) {
        if self.warm {
            self.end(account_gone);
        }
    }

    /// Settles the conflict of `work` as the user chose (ADR 0016). Only
    /// the signed-in account's conflicts can be settled. Returns whether
    /// there was one.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn resolve_conflict(
        &self,
        work: WorkId,
        keep: Keep,
        now: SystemTime,
    ) -> storage::Result<bool> {
        if !matches!(self.signed.get(), Signed::OnRecord | Signed::Account(_)) {
            return Ok(false);
        }
        self.store
            .resolve_sync_conflict(&self.key, work, keep, Timestamp::from_system_time(now))
    }

    /// As [`Engine::resolve_conflict`], only if the stored conflict is
    /// still `shown`: one that changed since the user saw it is left, and
    /// the screens get it anew.
    ///
    /// # Errors
    ///
    /// Database errors.
    pub fn resolve_shown_conflict(
        &self,
        shown: SyncConflict,
        keep: Keep,
        now: SystemTime,
    ) -> storage::Result<bool> {
        if !matches!(self.signed.get(), Signed::OnRecord | Signed::Account(_)) {
            return Ok(false);
        }
        self.store.resolve_sync_conflict_as_shown(
            &self.key,
            shown,
            keep,
            Timestamp::from_system_time(now),
        )
    }

    /// Who is signed in, as the progress writes read it.
    #[must_use]
    pub fn signed_in_account(&self) -> SignedInAccount {
        self.signed.clone()
    }

    /// The session ended: the lists read under it are dropped here, and
    /// the worker tells the screens ([`Engine::take_ended`]).
    fn end(&mut self, account_gone: bool) {
        // Adult works may have been shown if the account's setting allowed
        // them, if this run never learned it, or if its own lists hold one:
        // the list read has no adult filter.
        let adult = self.adult != Some(false)
            || self
                .remote
                .entries
                .iter()
                .any(|e| e.media.is_adult != Some(false));
        // The worker sends the screens empty lists itself; this copy goes
        // too, in defence, so nothing built from it later (a list edit's
        // answer) can bring the old account's lists back.
        self.remote = RemoteSnapshot::default();
        self.warm = false;
        // The adds were that account's; its own queue keeps them.
        self.adds.clear();
        let ended = Ended {
            account_gone,
            adult,
        };
        self.ended = Some(self.ended.map_or(ended, |e| e.and(ended)));
    }

    /// The session end not yet told to the screens, if any.
    pub fn take_ended(&mut self) -> Option<Ended> {
        self.ended.take()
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

    /// Keeps a new token, already checked to be `viewer`'s, in the secret
    /// store and drops the old session, so the next pass uses it.
    ///
    /// The sync state is claimed for `viewer` first, before the token is
    /// kept, the reply and any pass, so reading done from now on is queued
    /// for it and never for the account that owned the state before, and
    /// a kept token is always the owner's on record. If the claim cannot
    /// be written the sign-in is refused: no token is kept and nothing
    /// changes.
    ///
    /// # Errors
    ///
    /// [`SignInRefused`] when the claim cannot be written.
    pub fn sign_in(
        &mut self,
        token: &AccessToken,
        viewer: &Viewer,
        now: SystemTime,
    ) -> Result<SignedIn, SignInRefused> {
        if let Err(e) = self.claim(viewer, now) {
            tracing::error!("cannot record whose sync state this is, sign-in refused: {e}");
            return Err(SignInRefused);
        }
        let stored = self.tokens.save(token);
        let kept = self.note_sign_out(false);
        self.clear_pending = !kept;
        self.signed_out = false;
        self.delete_pending = false;
        self.note_unread = false;
        self.reset_session();
        self.adult = Some(viewer.display_adult == Some(true));
        self.signed.set(Signed::Account(account_id(viewer.id)));
        Ok(SignedIn { stored, kept })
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
        // The note closed the session too; if it could not be written,
        // this tries on its own.
        if noted {
            self.signed.set(Signed::Nobody);
        } else {
            self.close_session();
        }
        self.end(true);
        // What the links mirror is the account's list: it goes with the
        // account. The links themselves stay, so signing in again finds
        // its works matched; the next pass mirrors the list again.
        if let Err(e) = self.store.clear_link_state(&self.key) {
            tracing::warn!("cannot forget the signed-out account's list state: {e}");
        }
        if let Err(e) = self.store.clear_remote_lists(&self.key) {
            tracing::warn!("cannot forget the signed-out account's lists: {e}");
        }
        self.warm = false;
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
            held: self.store.outbox_held(&self.key).unwrap_or_default(),
            conflicts: if matches!(self.signed.get(), Signed::OnRecord | Signed::Account(_)) {
                self.store.sync_conflicts(&self.key).unwrap_or_default()
            } else {
                Vec::new()
            },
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
        self.close_session();
        self.end(false);
    }

    /// Notes that nobody is signed in any more, here and for the next
    /// start.
    fn close_session(&self) {
        self.signed.set(Signed::Nobody);
        if let Err(e) = self.store.close_tracker_session(&self.key) {
            tracing::warn!("cannot note that the session ended: {e}");
        }
    }

    fn signed_out_report(&self, retry_in: Option<Duration>, error: Option<String>) -> Report {
        Report {
            status: self.status(error),
            retry_in,
            ..Report::default()
        }
    }

    /// [`Engine::signed_out_report`] for a stop after the tracker was
    /// asked.
    fn stopped_report(
        &self,
        reach: Reach,
        retry_in: Option<Duration>,
        error: Option<String>,
    ) -> Report {
        Report {
            reach,
            ..self.signed_out_report(retry_in, error)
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
            self.close_session();
            self.end(false);
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        self.reread_note();
        if self.signed_out {
            if self.delete_pending && self.delete_token().is_ok() && self.note_sign_out(false) {
                self.delete_pending = false;
            }
            self.state = SessionState::SignedOut;
            self.signed.set(Signed::Nobody);
            self.drop_warm(true);
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        let Some(token) = self.tokens.load() else {
            self.state = SessionState::SignedOut;
            self.close_session();
            self.drop_warm(true);
            return Err(Box::new(self.signed_out_report(None, None)));
        };
        let token_digest = digest(&token);
        if self.refused == Some(token_digest) {
            self.state = SessionState::Expired;
            return Err(Box::new(self.signed_out_report(None, None)));
        }
        match session::check(token, self.tracker.as_ref(), now) {
            Opened::Ready(s) => {
                if let Err(e) = self.claim(&s.viewer, now) {
                    tracing::error!("cannot tell whose sync state this is: {e}");
                    self.state = SessionState::Unverified;
                    return Err(Box::new(self.stopped_report(
                        Reach::Answered,
                        Some(Duration::from_mins(1)),
                        Some(e.to_string()),
                    )));
                }
                self.adult = Some(s.viewer.display_adult == Some(true));
                self.signed.set(Signed::Account(account_id(s.viewer.id)));
                self.state = SessionState::SignedIn {
                    name: s.viewer.name.clone(),
                    avatar: s.viewer.avatar.clone(),
                };
                self.refused = None;
                self.warm = false;
                self.set_session(Some(s.clone()));
                Ok(s)
            }
            Opened::Not(state, err) => {
                if err.as_ref().is_some_and(Error::needs_login) {
                    self.refused = Some(token_digest);
                }
                // Refused by the tracker, or ran out while the app was
                // closed: either way nobody is signed in now.
                if state == SessionState::Expired {
                    self.close_session();
                    self.drop_warm(false);
                }
                let retry_in = err.as_ref().filter(|e| e.is_transient()).map(retry_after);
                let reach = err.as_ref().map_or(Reach::NotTried, Reach::of_error);
                self.state = state;
                Err(Box::new(self.stopped_report(
                    reach,
                    retry_in,
                    err.map(|e| e.to_string()),
                )))
            }
        }
    }

    /// Makes the session's account the owner of the sync state before
    /// anything is read or sent for it. If another account owned it, its
    /// links are gone (storage removed them) and its changes are held for
    /// it; the lists shown for it go too. Fails closed: without an answer
    /// no session opens, so nothing is sent to an account the state may
    /// not belong to.
    fn claim(&mut self, viewer: &Viewer, now: SystemTime) -> storage::Result<()> {
        let account = account_id(viewer.id);
        let claim =
            self.store
                .claim_tracker(&self.key, &account, Timestamp::from_system_time(now))?;
        if let Claim::Switched { .. } = claim {
            tracing::info!(
                "another account signed in: the links were reset and the last account's \
                 changes are held for it"
            );
            self.end(true);
        }
        Ok(())
    }

    /// A failed call: the session is dropped if the token was refused.
    fn failed(&mut self, e: &Error) -> Report {
        if e.needs_login() {
            self.token_refused();
        }
        Report {
            status: self.status(Some(e.to_string())),
            retry_in: (!e.needs_login()).then(|| retry_after(e)),
            reach: Reach::of_error(e),
            ..Report::default()
        }
    }

    fn read_remote(
        &self,
        s: &Session,
    ) -> Result<(RemoteSnapshot, Option<tracker::ScoreFormat>), Error> {
        let mut snap = RemoteSnapshot {
            owner: Some(s.viewer.id),
            ..RemoteSnapshot::default()
        };
        for kind in [MediaKind::Anime, MediaKind::Manga] {
            snap.entries
                .extend(self.tracker.list(&s.token, s.viewer.id, kind)?);
        }
        // The list names and the score format, in one read.
        let options = self.tracker.list_options(&s.token)?;
        if self.tracker.capabilities().custom_lists {
            snap.custom_lists = options.custom_lists;
        }
        Ok((snap, options.score_format))
    }

    /// Runs one pass.
    pub fn cycle(&mut self, now: SystemTime) -> Report {
        self.arm_removals(now);
        let s = match self.ensure_session(now) {
            Ok(s) => s,
            Err(report) => return *report,
        };
        let remote = match self.read_remote(&s) {
            Ok((r, format)) => {
                self.entries.score_format = format;
                r
            }
            Err(e) => return self.failed(&e),
        };
        match self.reconcile(&s, remote, now) {
            Ok(report) => report,
            Err(e) => {
                tracing::warn!("sync could not use the library database: {e}");
                Report {
                    status: self.status(Some(e.to_string())),
                    retry_in: Some(Duration::from_mins(1)),
                    // The lists were read.
                    reach: Reach::Answered,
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
        // Claimed for this account when the session opened.
        let owner = store.tracker_owner(key)?;
        let account = account_id(s.viewer.id);
        if owner.as_ref().map(|o| &o.account) != Some(&account) {
            return Err(storage::Error::Invalid(
                "the sync state belongs to another account".into(),
            ));
        }

        // Links of every local work, after linking new ones.
        let mut links: BTreeMap<WorkId, TrackerLink> = BTreeMap::new();
        let mut kinds: BTreeMap<WorkId, library::MediaKind> = BTreeMap::new();
        let mut unlinked = Vec::new();
        // Works the user unlinked are not matched by title again.
        let refused = store.auto_link_off(key)?;
        for work in store.works(None)? {
            kinds.insert(work.id, work.kind);
            match store.link(work.id, key)? {
                Some(l) => {
                    links.insert(work.id, l);
                }
                None if refused.contains(&work.id) => {}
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
        // without its catch-up. Only over an entry with no progress that
        // is still planned, though (ADR 0016): over any other lower
        // progress, the tracker may have been reset on purpose, and the
        // planner asks. Later only reading queues updates, so a progress
        // the user lowered on the tracker stays lowered.
        for (work, entry) in auto_link(&unlinked, &remote.entries, &taken) {
            let read = counted_progress(
                store,
                work,
                kinds.get(&work).copied(),
                owner.as_ref(),
                entry.media.episodes,
            )?;
            let untouched =
                entry.progress.count == 0 && entry.status == tracker::ListStatus::Planning;
            if untouched && read > entry.progress.count {
                let update = ProgressUpdate {
                    chapters: read,
                    volumes: None,
                    status: None,
                };
                store.outbox_enqueue_for(
                    work,
                    key,
                    Some(&account),
                    update,
                    Timestamp::from_system_time(now),
                )?;
            }
            let link = link_from(work, key, entry, now);
            store.set_link(link.clone())?;
            links.insert(work, link);
            links_changed = true;
        }
        // A link that mirrors nothing yet (moved to another entry by the
        // user, which dropped what was queued for the old one, or made by
        // placing a download) is a work linked just now: once its entry is
        // in the lists, it catches up or is asked about exactly as one
        // linked by its title. A change queued for it since decides by
        // itself, against no base (below).
        let queued: BTreeSet<WorkId> = store
            .outbox_dequeue(key, usize::MAX >> 1)?
            .into_iter()
            .filter_map(|o| o.work())
            .collect();
        let asked: BTreeSet<WorkId> = store.sync_conflicts(key)?.iter().map(|c| c.work).collect();
        for (work, link) in &mut links {
            if mirrors_something(link) || queued.contains(work) || asked.contains(work) {
                continue;
            }
            let Some(entry) = work_key(work, link).and_then(|wk| {
                remote
                    .entries
                    .iter()
                    .find(|e| e.media.kind == wk.kind && e.media.id == wk.id)
            }) else {
                continue;
            };
            let read = counted_read(store, *work, owner.as_ref(), None)?;
            let untouched =
                entry.progress.count == 0 && entry.status == tracker::ListStatus::Planning;
            if untouched && read > entry.progress.count {
                let update = ProgressUpdate {
                    chapters: read,
                    volumes: None,
                    status: None,
                };
                store.outbox_enqueue_for(
                    *work,
                    key,
                    Some(&account),
                    update,
                    Timestamp::from_system_time(now),
                )?;
            }
            // Written only while the link is still on that entry: the
            // user may have moved or removed it since it was read.
            let fresh = link_from(*work, key, entry, now);
            if store.refresh_link(fresh.clone())? {
                *link = fresh;
                links_changed = true;
            }
        }
        let by_work: BTreeMap<WorkId, WorkKey> = links
            .iter()
            .filter_map(|(w, l)| Some((*w, work_key(w, l)?)))
            .collect();
        // What the last sync saw, field by field (ADR 0016): a work waiting
        // for the user keeps the base its conflict was found against; else
        // the lists the last pass kept; else what the link mirrors. A link
        // that mirrors nothing has no base: whatever the lists held for its
        // entry, nothing is known of this device's side of it.
        let waiting: BTreeMap<WorkId, SyncConflict> = store
            .sync_conflicts(key)?
            .into_iter()
            .map(|c| (c.work, c))
            .collect();
        let seen: BTreeMap<WorkKey, Base> = self.last_lists().map_or_default(|l| {
            l.entries
                .iter()
                .map(|e| {
                    (
                        WorkKey {
                            kind: e.media.kind,
                            id: e.media.id,
                        },
                        Base {
                            count: e.progress.count,
                            status: e.status,
                            device: None,
                        },
                    )
                })
                .collect()
        });
        // This device's side of the base: its own progress when each work
        // last synced.
        let device_bases = store.device_bases(key)?;
        let rewatches = store.rewatches(key)?;
        let mut local = Vec::new();
        let listed_total = |wk: &WorkKey| {
            remote
                .entries
                .iter()
                .find(|e| e.media.kind == wk.kind && e.media.id == wk.id)
                .and_then(|e| e.media.episodes)
        };
        for (work, wk) in &by_work {
            let link = &links[work];
            let read = counted_progress(
                store,
                *work,
                kinds.get(work).copied(),
                owner.as_ref(),
                listed_total(wk),
            )?;
            let mirrored = link
                .status
                .zip(link.remote_progress)
                .map(|(status, count)| Base {
                    count,
                    status: convert::to_remote_status(status),
                    device: None,
                });
            let base = waiting
                .get(work)
                .map(|c| Base {
                    count: c.base.progress,
                    status: convert::to_remote_status(c.base.status),
                    device: c.base.device,
                })
                .or_else(|| {
                    mirrors_something(link)
                        .then(|| seen.get(wk).or(mirrored.as_ref()))
                        .flatten()
                        .map(|b| Base {
                            device: device_bases.get(work).copied(),
                            ..*b
                        })
                });
            // This device's own reading: what it would send, and what can
            // or cannot follow the tracker down.
            local.push(LocalEntry {
                key: *wk,
                progress: Progress {
                    count: read,
                    volumes: 0,
                },
                status: link.status.map(convert::to_remote_status),
                status_changed_at: link.synced_at.map(convert::to_system_time),
                base,
                held: waiting.contains_key(work),
                rewatch: rewatches.contains_key(work),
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
                let wk = match &o.target {
                    OutboxTarget::Work(w) => *by_work.get(w)?,
                    OutboxTarget::Remote { kind, id } => WorkKey {
                        kind: convert::to_remote_kind(*kind),
                        id: convert::to_remote_id(id)?,
                    },
                };
                Some(OutboxChange {
                    outbox_id: u64::try_from(o.id.raw()).ok()?,
                    key: wk,
                    adds: o.adds,
                    progress: Progress {
                        count: o.update.chapters,
                        volumes: o.update.volumes.unwrap_or(0),
                    },
                    status: o.update.status.map(convert::to_remote_status),
                    changed_at: convert::to_system_time(o.enqueued_at),
                })
            })
            .collect();
        // The adds of this batch, by row, to take back when refused, with
        // their failed tries so far.
        let failed_tries: BTreeMap<u64, u32> = outbox
            .iter()
            .filter_map(|o| Some((u64::try_from(o.id.raw()).ok()?, o.attempts)))
            .collect();
        let add_rows: BTreeMap<u64, WorkKey> = changes
            .iter()
            .filter(|c| c.adds)
            .map(|c| (c.outbox_id, c.key))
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
        let mut conflicts: Vec<Conflict> = plan.conflicts.clone();
        let mut refused_adds = Vec::new();
        // An add failed without a clear refusal: it is tried again soon.
        let mut add_unsure = false;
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
            // What the tracker has now, written or only read: the base
            // the next pass compares with.
            for entry in sent.updated.into_iter().chain(sent.fresh) {
                remote.upsert(entry);
            }
            conflicts.extend(sent.conflicts);
            match sent.stopped_by {
                None => {}
                Some(e) if e.needs_login() || e.is_transient() => {
                    stopped_by = Some(e);
                    break;
                }
                Some(e) => {
                    tracing::info!("the tracker refused a change: {e}");
                    for id in &sent.remaining {
                        // An add the tracker clearly refused is not tried
                        // again: it comes off the lists at once, and the
                        // user is told. Any other failure (an answer that
                        // could not be read, say, after the write may
                        // have happened) keeps it queued, for the next
                        // pass's fresh read to settle, up to the tries
                        // every change gets.
                        if let Some(wk) = add_rows.get(id) {
                            let attempt = failed_tries.get(id).copied().unwrap_or(0) + 1;
                            if !refuses(&e) && attempt < MAX_ATTEMPTS {
                                store.outbox_fail(outbox_id(id), &e.to_string())?;
                                add_unsure = true;
                                continue;
                            }
                            store.outbox_ack(outbox_id(id))?;
                            self.adds.remove(wk);
                            if !refused_adds.iter().any(|r: &AddRefused| r.key == *wk) {
                                refused_adds.push(AddRefused {
                                    key: *wk,
                                    error: e.to_string(),
                                });
                            }
                        } else {
                            store.outbox_fail(outbox_id(id), &e.to_string())?;
                        }
                    }
                    refusal = Some(e);
                }
            }
        }

        // Entry edits, after the adds and progress above, so an entry
        // added in this pass is there to edit.
        let mut refused_edits = Vec::new();
        let mut edit_unsure = false;
        if stopped_by.is_none() {
            let sent = entries::send(
                &mut entries::Pass {
                    store,
                    tracker: self.tracker.as_ref(),
                    key,
                    account: &account,
                    token: &s.token,
                    user: s.viewer.id,
                    backup_dir: &self.backup_dir,
                    state: &mut self.entries,
                },
                &mut remote,
                now,
            )?;
            refused_edits = sent.refused;
            edit_unsure = sent.unsure;
            stopped_by = sent.stopped_by;
        }

        // Works waiting for the user, kept for the next start and the
        // indicator. Their links keep the base they were found against.
        // A work the user moved to another entry or unlinked since its
        // link was read is not asked about: the question was the old
        // entry's.
        let mut held: Vec<SyncConflict> = Vec::new();
        for (work, wk) in &by_work {
            let Some(c) = conflicts.iter().find(|c| c.key == *wk) else {
                continue;
            };
            let moved = store
                .link(*work, key)?
                .is_none_or(|l| l.remote_id != links[work].remote_id);
            if !moved {
                held.push(domain_conflict(*work, c));
            }
        }
        store.set_sync_conflicts(key, &account, held.clone())?;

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
        // Works still with changes queued keep this device's side of the
        // base as it was, so those changes still count as the device's.
        let still_queued: BTreeSet<WorkId> = store
            .outbox_dequeue(key, usize::MAX >> 1)?
            .into_iter()
            .filter_map(|o| match o.target {
                OutboxTarget::Work(w) => Some(w),
                OutboxTarget::Remote { .. } => None,
            })
            .collect();
        // The links were read before the pushes: one the user moved or
        // removed since keeps what the user did, and nothing found for
        // its old entry is written to it.
        let mut device_now = Vec::new();
        for (work, wk) in &by_work {
            if held.iter().any(|c| c.work == *work) {
                continue;
            }
            if let Some(entry) = entries.get(wk) {
                let fresh = link_from(*work, key, entry, now);
                if !same_state(&fresh, &links[work]) && store.refresh_link(fresh.clone())? {
                    links_changed = true;
                }
                if !still_queued.contains(work) {
                    let read = counted_progress(
                        store,
                        *work,
                        kinds.get(work).copied(),
                        owner.as_ref(),
                        entry.media.episodes,
                    )?;
                    device_now.push((*work, fresh.remote_id, read));
                }
            }
        }
        store.set_device_bases(key, device_now)?;
        // The tracker's cover of each linked entry, kept with the link so
        // the work keeps it once the entry leaves the lists. The lists'
        // cover wins over one a page kept; an entry listed with none
        // leaves what is kept, so a page's cover is not cleared by every
        // pass and written again by every visit.
        let covers = by_work
            .iter()
            .filter_map(|(work, wk)| {
                let cover = entries.get(wk)?.cover.as_ref()?;
                Some((
                    *work,
                    convert::to_domain_remote(wk.id),
                    Some(cover.as_str().to_owned()),
                ))
            })
            .collect();
        if store.set_link_covers(key, covers)? > 0 {
            links_changed = true;
        }
        // A rewatch ends once the tracker is back where this device was.
        let caught_up: Vec<WorkId> = rewatches
            .iter()
            .filter(|(work, from)| {
                by_work
                    .get(work)
                    .and_then(|wk| entries.get(wk))
                    .is_some_and(|e| e.progress.count >= **from)
            })
            .map(|(work, _)| *work)
            .collect();
        if !caught_up.is_empty() {
            store.end_rewatches(key, caught_up)?;
        }

        // The lists as they are now: shown at the next start before the
        // tracker answers, and the next pass's base.
        if let Err(e) = store.set_remote_lists(
            key,
            &account,
            last_lists::encode(&remote, s.viewer.title_language),
            Timestamp::from_system_time(now),
        ) {
            tracing::warn!("cannot keep the lists for the next start: {e}");
        }
        self.remote = remote;
        self.prune_adds()?;
        let reach = stopped_by.as_ref().map_or(Reach::Answered, Reach::of_error);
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
            None if !plan.deferred.is_empty() || add_unsure || edit_unsure => {
                (refusal.map(|e| e.to_string()), Some(Duration::from_mins(1)))
            }
            None => (refusal.map(|e| e.to_string()), None),
        };
        Ok(Report {
            status: self.status(error),
            remote: Some(Arc::new(self.shown())),
            links_changed,
            retry_in,
            reach,
            refused_adds,
            refused_edits,
            entries_due_in: self.entries_due_in(now),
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
        record_progress(&self.store, &self.key, &self.signed, chapter, progress)
    }

    /// [`record_playback`] for this engine's store and tracker, with the
    /// lists the last pass kept and `chain`.
    ///
    /// # Errors
    ///
    /// Database errors.
    #[cfg(test)]
    pub fn record_playback(
        &self,
        chapter: ChapterId,
        progress: EpisodeProgress,
        chain: Option<&SeasonChain>,
    ) -> storage::Result<bool> {
        let lists = self.last_lists();
        let context = WatchContext {
            lists: lists.as_ref(),
            chain,
        };
        record_playback(
            &self.store,
            &self.key,
            &self.signed,
            chapter,
            progress,
            context,
        )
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
        Ok(Arc::new(self.shown()))
    }

    /// The lists as the screens show them: the tracker's, with the works
    /// whose add is still queued.
    #[must_use]
    pub fn shown(&self) -> RemoteSnapshot {
        let mut snap = self.remote.clone();
        for (key, entry) in &self.adds {
            let listed = snap
                .entries
                .iter()
                .any(|e| e.media.kind == key.kind && e.media.id == key.id);
            if !listed {
                snap.entries.push(entry.clone());
            }
        }
        snap
    }

    /// Forgets the shown adds whose queued add is gone: sent, settled or
    /// taken back.
    fn prune_adds(&mut self) -> storage::Result<()> {
        if self.adds.is_empty() {
            return Ok(());
        }
        let queued: BTreeSet<WorkKey> = self
            .store
            .outbox_dequeue(&self.key, usize::MAX >> 1)?
            .into_iter()
            .filter(|o| o.adds)
            .filter_map(|o| match o.target {
                OutboxTarget::Remote { kind, id } => Some(WorkKey {
                    kind: convert::to_remote_kind(kind),
                    id: convert::to_remote_id(&id)?,
                }),
                OutboxTarget::Work(_) => None,
            })
            .collect();
        self.adds.retain(|k, _| queued.contains(k));
        Ok(())
    }

    /// Queues adding `add` to the lists of the account signed in, and
    /// shows it there at once. The add is the account's (ADR 0007): it is
    /// queued only when that account is the one whose lists were shown,
    /// and sent only while it owns the sync state. Returns the lists as
    /// they show now.
    ///
    /// # Errors
    ///
    /// [`AddError`].
    pub fn queue_add(
        &mut self,
        add: &ListAdd,
        now: SystemTime,
    ) -> Result<Arc<RemoteSnapshot>, AddError> {
        // The page only offers it for works the account may see; checked
        // again here, so no other path adds a hidden work.
        if add.media.is_adult != Some(false) && self.adult != Some(true) {
            return Err(AddError::Hidden);
        }
        let owner = self.store.tracker_owner(&self.key).map_err(|e| {
            tracing::warn!("cannot read whose sync state this is: {e}");
            AddError::Store
        })?;
        let account = match self.signed.get() {
            Signed::Account(a) => a,
            Signed::OnRecord => owner
                .as_ref()
                .map(|o| o.account.clone())
                .ok_or(AddError::SignedOut)?,
            Signed::Nobody | Signed::SigningIn => return Err(AddError::SignedOut),
        };
        if account != account_id(add.owner) || owner.map(|o| o.account) != Some(account.clone()) {
            return Err(AddError::WrongAccount);
        }
        let key = add.key();
        self.store
            .outbox_enqueue_add(
                &self.key,
                &account,
                convert::to_local_kind(key.kind),
                &convert::to_domain_remote(key.id),
                convert::to_domain_status(add.status),
                Timestamp::from_system_time(now),
            )
            .map_err(|e| {
                tracing::warn!("cannot queue the add: {e}");
                AddError::Store
            })?;
        self.adds.insert(key, add.entry());
        Ok(Arc::new(self.shown()))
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
    signed: &SignedInAccount,
    chapter: ChapterId,
    progress: ChapterProgress,
) -> storage::Result<bool> {
    // The progress is recorded even if the update cannot be worked out;
    // the work's next link catch-up or reading queues it then. The update
    // is worked out for the account signed in now, and stays that
    // account's if another signs in before it is written.
    let queue = if progress.completed {
        update_for(store, key, &signed.get(), chapter).unwrap_or_else(|e| {
            tracing::warn!("cannot work out the tracker update for a chapter: {e}");
            None
        })
    } else {
        None
    };
    // Progress and its update are written in one transaction, so a crash
    // never keeps one without the other.
    let (_, queued) = store.record_reading_progress(chapter, progress, queue)?;
    Ok(queued.is_some_and(|q| q.applied))
}

/// The update finishing `chapter` would queue: the work's highest read
/// chapter with this one, as [`counted_read`] counts it for the account
/// the reading belongs to, if the work is linked and that is above the
/// tracker's progress. Never lower than what the tracker has.
///
/// Whose reading it is (ADR 0007) follows who is signed in, never only
/// the owner on record, which may still be the account before:
///
/// - An account signed in: its own, if the state is claimed for it. It
///   always is: a sign-in claims the state before it is known here, and
///   a session claims it before it opens. If the owner on record is
///   another account anyway (another instance claimed it meanwhile),
///   nothing is queued.
/// - A sign-in under way, or nobody signed in: nobody's, and nothing is
///   queued. The reading stays on the device; the first account to sign
///   in there adopts it all, and an account that takes the state over
///   counts only what is read after it did.
/// - Not known yet in this run, with the database saying an account was
///   signed in when the last run stopped: the owner on record's, whose
///   token is the one kept, since a sign-in claims the state before it
///   keeps the token. Without that, the run starts with nobody signed in.
fn update_for(
    store: &Store,
    key: &TrackerKey,
    signed: &Signed,
    chapter: ChapterId,
) -> storage::Result<Option<Queue>> {
    let Some(ch) = store.chapter(chapter)? else {
        return Ok(None);
    };
    let Some(link) = store.link(ch.work, key)? else {
        return Ok(None);
    };
    let owner = store.tracker_owner(key)?;
    let (tag, read) = match signed {
        Signed::Account(a) => {
            if owner.as_ref().map(|o| &o.account) != Some(a) {
                return Ok(None);
            }
            (
                Some(a.clone()),
                counted_read(store, ch.work, owner.as_ref(), ch.number)?,
            )
        }
        Signed::OnRecord => (
            owner.as_ref().map(|o| o.account.clone()),
            counted_read(store, ch.work, owner.as_ref(), ch.number)?,
        ),
        Signed::Nobody | Signed::SigningIn => return Ok(None),
    };
    // In a rewatch the user kept, the chapter just read is the progress,
    // not the highest ever read here.
    let read = if store.rewatches(key)?.contains_key(&ch.work) {
        ch.number.map_or(0, library::Number::floor)
    } else {
        read
    };
    if link.remote_progress.is_some_and(|r| r >= read) {
        return Ok(None);
    }
    Ok(Some(Queue {
        tracker: key.clone(),
        owner: tag,
        update: ProgressUpdate {
            chapters: read,
            volumes: None,
            status: None,
        },
        target: None,
    }))
}

/// What is known of the tracker, beyond the links, when an episode is
/// watched: the lists as the last pass read them, for an entry no local
/// work is linked to and for episode counts, and the season chain of the
/// work's entry when the app has read it, for episodes numbered from the
/// show's first season on. Without a chain, an episode past the linked
/// entry's known count is queued for nobody: it waits until it is
/// watched again with the chain known.
#[derive(Debug, Clone, Copy, Default)]
pub struct WatchContext<'a> {
    /// The lists last read. Used only when they are the account's the
    /// update is worked out for.
    pub lists: Option<&'a RemoteSnapshot>,
    /// The season chain of the linked entry.
    pub chain: Option<&'a SeasonChain>,
}

/// Records playback of an episode of `store` and, when it is watched and
/// the tracker `key` should hear of it, queues the update in the same
/// transaction (ADR 0024): see [`watched`] for the rules. Returns whether
/// an update was queued. Offline, it waits in the outbox like any other.
///
/// # Errors
///
/// Database errors, and those of [`Store::record_playback`].
pub fn record_playback(
    store: &Store,
    key: &TrackerKey,
    signed: &SignedInAccount,
    chapter: ChapterId,
    progress: EpisodeProgress,
    context: WatchContext<'_>,
) -> storage::Result<bool> {
    // As for reading: the playback is recorded even if the update cannot
    // be worked out, and the update is the signed-in account's.
    let queue = if progress.watched.is_some() {
        watched_update_for(store, key, &signed.get(), chapter, context).unwrap_or_else(|e| {
            tracing::warn!("cannot work out the tracker update for an episode: {e}");
            None
        })
    } else {
        None
    };
    let (_, queued) = store.record_playback(chapter, progress, queue)?;
    Ok(queued.is_some_and(|q| q.applied))
}

/// Records playback of video `file` of `download`, a stream still in
/// the engine (ADR 0026), and, when it is watched and the tracker `key`
/// should hear of it, queues the update in the same transaction (ADR
/// 0024): for the local work linked to its entry if there is one, else
/// for the entry by the tracker's id. See [`stream_update_for`]. Returns
/// whether an update was queued.
///
/// # Errors
///
/// Database errors, and those of
/// [`Store::download_record_playback_and_enqueue`].
pub fn record_stream_playback(
    store: &Store,
    key: &TrackerKey,
    signed: &SignedInAccount,
    download: domain::ids::DownloadId,
    file: u32,
    progress: EpisodeProgress,
    context: WatchContext<'_>,
) -> storage::Result<bool> {
    let queue = if progress.watched.is_some() {
        stream_update_for(store, key, &signed.get(), download, file, context).unwrap_or_else(|e| {
            tracing::warn!("cannot work out the tracker update for a streamed episode: {e}");
            None
        })
    } else {
        None
    };
    let (_, queued) =
        store.download_record_playback_and_enqueue(download, file, progress, queue)?;
    Ok(queued.is_some_and(|q| q.applied))
}

/// The update watching video `file` of `download` to the end would
/// queue. The entry is the one the file selection recorded for that
/// video, else the one the download was picked for, on `key`'s tracker;
/// the episode is the single whole episode its name gives, a number of
/// that entry. Its state is that of the local work linked to the entry,
/// if any, else the lists last read; the highest watched counts that
/// work's episodes and the cached episodes of the entry. An episode past
/// the entry's known count, a file that names no single episode, and a
/// download of no entry queue nothing.
fn stream_update_for(
    store: &Store,
    key: &TrackerKey,
    signed: &Signed,
    download: domain::ids::DownloadId,
    file: u32,
    context: WatchContext<'_>,
) -> storage::Result<Option<Queue>> {
    use domain::download::FileRole;
    let Some(d) = store.download(download)? else {
        return Ok(None);
    };
    let Some(target) = d.target.as_ref().filter(|t| t.tracker == *key) else {
        return Ok(None);
    };
    let Some(video) = store
        .download_files(download)?
        .into_iter()
        .find(|f| f.index == file)
    else {
        return Ok(None);
    };
    let Some(range) = video
        .anime
        .filter(|a| a.role == FileRole::Video)
        .and_then(|a| a.episodes)
        .filter(|r| r.is_single())
    else {
        return Ok(None);
    };
    let number = range.start().number();
    if library::Number::whole(number.floor()) != Some(number) || number.floor() == 0 {
        return Ok(None);
    }
    let this = number.floor();
    let entry = store
        .download_entries(download)?
        .into_iter()
        .find(|(index, _)| *index == file)
        .map_or_else(|| target.remote_id.clone(), |(_, e)| e);
    let Some(remote) = convert::to_remote_id(&entry) else {
        return Ok(None);
    };
    let Some((tag, owner)) = counting_account(store, key, signed)? else {
        return Ok(None);
    };
    let since = owner.as_ref().and_then(|o| o.since);
    let lists = context.lists.filter(|l| {
        l.owner
            .map(account_id)
            .is_some_and(|o| tag.as_ref() == Some(&o))
    });
    let listed = lists.and_then(|l| {
        l.entries
            .iter()
            .find(|e| e.media.kind == MediaKind::Anime && e.media.id == remote)
    });
    let total = listed.and_then(|e| e.media.episodes).or_else(|| {
        context
            .chain
            .and_then(|c| c.entries.iter().find(|e| e.work.id == remote))
            .and_then(|e| e.work.episodes)
    });
    if total.is_some_and(|t| t > 0 && this > t) {
        return Ok(None);
    }
    // The cached episodes of the entry watched by this account.
    let mut highest = super::model::load_cached(store, remote)
        .iter()
        .filter(|c| {
            c.playback
                .and_then(|p| p.watched)
                .is_some_and(|w| since.is_none_or(|s| w.at >= s))
        })
        .map(|c| c.number)
        .max()
        .unwrap_or(0);
    let linked = match store.works_linked_to(key, &entry)?.first() {
        Some(work) => store.link(*work, key)?.map(|l| (*work, l)),
        None => None,
    };
    let (state, queue_target) = match linked {
        Some((work, link)) => {
            let placement = watched::Placement {
                linked: remote,
                linked_total: total,
                own_season: own_season(store, work)?,
                seasons: None,
            };
            let local = store
                .watched_episodes(work, since)?
                .iter()
                .filter_map(|e| placement.entry_of(e.season.map(Season::get), episode_number(e)))
                .map(|(_, n)| n)
                .max()
                .unwrap_or(0);
            highest = highest.max(local);
            (
                watched::EntryState {
                    status: link.status,
                    progress: link.remote_progress,
                    total,
                    rewatch: store.rewatches(key)?.contains_key(&work),
                },
                OutboxTarget::Work(work),
            )
        }
        None => (
            watched::EntryState {
                status: listed.map(|e| convert::to_domain_status(e.status)),
                progress: listed.map(|e| e.progress.count),
                total,
                rewatch: false,
            },
            OutboxTarget::Remote {
                kind: library::MediaKind::Anime,
                id: entry,
            },
        ),
    };
    let Some(update) = watched::update(&state, highest, this) else {
        return Ok(None);
    };
    Ok(Some(Queue {
        tracker: key.clone(),
        owner: tag,
        update,
        target: Some(queue_target),
    }))
}

/// The update watching `chapter` to the end would queue, for the entry
/// it is ([`watched::Placement`]): its highest watched episode, as the
/// account the watching belongs to counts it ([`update_for`] says whose
/// that is), if the entry is on a list and that is above what the
/// tracker confirmed ([`watched::update`]).
fn watched_update_for(
    store: &Store,
    key: &TrackerKey,
    signed: &Signed,
    chapter: ChapterId,
    context: WatchContext<'_>,
) -> storage::Result<Option<Queue>> {
    let Some(episode) = store.episode(chapter)? else {
        return Ok(None);
    };
    let Some(link) = store.link(episode.work, key)? else {
        return Ok(None);
    };
    let Some((tag, owner)) = counting_account(store, key, signed)? else {
        return Ok(None);
    };
    let Some(linked) = convert::to_remote_id(&link.remote_id) else {
        return Ok(None);
    };
    // Lists of another account say nothing of this one's entries.
    let lists = context.lists.filter(|l| {
        l.owner
            .map(account_id)
            .is_some_and(|o| tag.as_ref() == Some(&o))
    });
    let listed = |id: RemoteId| {
        lists.and_then(|l| {
            l.entries
                .iter()
                .find(|e| e.media.kind == MediaKind::Anime && e.media.id == id)
        })
    };
    let chain = context.chain.filter(|c| !c.cut_before);
    // A chain the linked entry is not a season of maps nothing:
    // `Placement` keeps every episode the linked entry's then.
    let seasons: Option<Vec<(RemoteId, Option<u32>)>> = chain.map(|c| c.seasons().collect());
    let total_of = |id: RemoteId| {
        listed(id).and_then(|e| e.media.episodes).or_else(|| {
            chain
                .and_then(|c| c.entries.iter().find(|e| e.work.id == id))
                .and_then(|e| e.work.episodes)
        })
    };
    let placement = watched::Placement {
        linked,
        linked_total: total_of(linked),
        own_season: own_season(store, episode.work)?,
        seasons: seasons.as_deref(),
    };
    let at_entry =
        |e: &EpisodeRef| placement.entry_of(e.season.map(Season::get), episode_number(e));
    let Some((target, this)) = at_entry(&episode) else {
        return Ok(None);
    };
    let highest = store
        .watched_episodes(episode.work, owner.as_ref().and_then(|o| o.since))?
        .iter()
        .filter_map(at_entry)
        .filter(|(id, _)| *id == target)
        .map(|(_, n)| n)
        .max()
        .unwrap_or(0);
    let rewatches = store.rewatches(key)?;
    let linked_state = |link: &TrackerLink, work: WorkId| watched::EntryState {
        status: link.status,
        progress: link.remote_progress,
        total: total_of(target),
        rewatch: rewatches.contains_key(&work),
    };
    let (state, queue_target) = if target == linked {
        (linked_state(&link, episode.work), None)
    } else {
        // Another entry: by the local work linked to it, if there is one,
        // else by the tracker's id, as the lists last showed it.
        let remote = convert::to_domain_remote(target);
        let other = match store.works_linked_to(key, &remote)?.first() {
            Some(work) => store.link(*work, key)?.map(|l| (*work, l)),
            None => None,
        };
        match other {
            Some((work, l)) => (linked_state(&l, work), Some(OutboxTarget::Work(work))),
            None => (
                watched::EntryState {
                    status: listed(target).map(|e| convert::to_domain_status(e.status)),
                    progress: listed(target).map(|e| e.progress.count),
                    total: total_of(target),
                    rewatch: false,
                },
                Some(OutboxTarget::Remote {
                    kind: library::MediaKind::Anime,
                    id: remote,
                }),
            ),
        }
    };
    let Some(update) = watched::update(&state, highest, this) else {
        return Ok(None);
    };
    Ok(Some(Queue {
        tracker: key.clone(),
        owner: tag,
        update,
        target: queue_target,
    }))
}

/// Whose a change worked out now is, by the rule [`update_for`] gives:
/// the account to queue it for and the owner on record; `None` when it
/// is nobody's and nothing is queued.
fn counting_account(
    store: &Store,
    key: &TrackerKey,
    signed: &Signed,
) -> storage::Result<Option<(Option<AccountId>, Option<TrackerOwner>)>> {
    let owner = store.tracker_owner(key)?;
    let tag = match signed {
        Signed::Account(a) => {
            if owner.as_ref().map(|o| &o.account) != Some(a) {
                return Ok(None);
            }
            Some(a.clone())
        }
        Signed::OnRecord => owner.as_ref().map(|o| o.account.clone()),
        Signed::Nobody | Signed::SigningIn => return Ok(None),
    };
    Ok(Some((tag, owner)))
}

/// The domain's record of a conflict the planner found for `work`.
fn domain_conflict(work: WorkId, c: &Conflict) -> SyncConflict {
    let side = |s: &plan_sync::Side| ConflictSide {
        progress: s.count,
        status: convert::to_domain_status(s.status),
        changed_at: s.changed_at.map(Timestamp::from_system_time),
    };
    SyncConflict {
        work,
        base: ConflictBase {
            progress: c.base.count,
            status: convert::to_domain_status(c.base.status),
            device: c.base.device,
        },
        device: side(&c.local),
        tracker: side(&c.remote),
        progress: c.progress,
        status: c.status,
        removed: c.removed,
    }
}

/// Whether `e` is the tracker plainly refusing a change, as opposed to a
/// failure whose outcome is unknown.
fn refuses(e: &Error) -> bool {
    match e {
        Error::NotFound
        | Error::Invalid(_)
        | Error::Conflict(_)
        | Error::Unsupported(_)
        | Error::AdultHidden => true,
        Error::Server { status, .. } => (400..500).contains(status),
        _ => false,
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
#[cfg(test)]
mod upgrade_tests;
#[cfg(test)]
mod watched_tests;

mod entries;
