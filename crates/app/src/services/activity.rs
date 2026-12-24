// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the app is doing in the background, for the activity indicator
//! at the bottom of the sidebar: tracker sync, the connection and
//! downloads, folded into one state with one priority order.
//!
//! - [`Connectivity`] is the one offline signal. Sync passes and
//!   catalogue reads report into it whether the tracker answered, so a
//!   screen that failed offline and the indicator agree. Nothing polls.
//! - [`SyncActivity`] adds what [`SyncStatus`] cannot say after the
//!   fact: whether a pass runs now, when one last succeeded and when the
//!   next retry is due.
//! - [`summarize`] picks the state to show: error, then offline, then
//!   downloading, then syncing, then idle.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, SystemTime},
};

use super::{session::SessionState, sync::SyncStatus};

/// Whether a call reached the tracker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    /// No call was made: signed out, or the pass stopped before one.
    #[default]
    NotTried,
    /// The tracker answered, whatever it said.
    Answered,
    /// The tracker could not be reached: DNS, TLS, connection or timeout.
    Unreachable,
}

impl Reach {
    /// How far a call that ended in `result` got.
    #[must_use]
    pub fn of<T>(result: &Result<T, tracker::Error>) -> Self {
        result.as_ref().err().map_or(Self::Answered, Self::of_error)
    }

    /// How far a call that failed with `e` got.
    #[must_use]
    pub fn of_error(e: &tracker::Error) -> Self {
        match e {
            tracker::Error::Transport(_) => Self::Unreachable,
            // Refused before anything was sent.
            tracker::Error::Invalid(_) | tracker::Error::Unsupported(_) => Self::NotTried,
            _ => Self::Answered,
        }
    }
}

/// The connection, as the last call that went out found it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Network {
    /// Nothing has been asked yet.
    #[default]
    Unknown,
    /// The last call reached the tracker.
    Online,
    /// The last call could not reach it.
    Offline,
}

/// Called from any thread when [`Connectivity`] changes.
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// The one offline signal, shared by everything that calls the tracker.
/// Any call that reaches it means online, any that cannot means offline:
/// the latest wins.
#[derive(Default)]
pub struct Connectivity {
    state: AtomicU8,
    on_change: Mutex<Option<OnChange>>,
}

impl std::fmt::Debug for Connectivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Connectivity").field(&self.get()).finish()
    }
}

impl Connectivity {
    /// Calls `on_change` whenever the state changes, from the thread that
    /// reported it.
    pub fn on_change(&self, on_change: OnChange) {
        *self
            .on_change
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(on_change);
    }

    /// The state now.
    #[must_use]
    pub fn get(&self) -> Network {
        match self.state.load(Ordering::Acquire) {
            1 => Network::Online,
            2 => Network::Offline,
            _ => Network::Unknown,
        }
    }

    /// Records how a call went. Returns whether the state changed.
    pub fn report(&self, reach: Reach) -> bool {
        let changed = match reach {
            Reach::NotTried => false,
            Reach::Answered => self.state.swap(1, Ordering::AcqRel) != 1,
            Reach::Unreachable => self.state.swap(2, Ordering::AcqRel) != 2,
        };
        self.changed(changed)
    }

    /// An attempt to check the connection asked nothing, e.g. a sync pass
    /// while signed out: an old "offline" is no longer known to hold, so
    /// it goes back to unknown, and a stale offline never outlives the
    /// attempt to check it. Online stays. Returns whether it changed.
    pub fn forget_offline(&self) -> bool {
        let changed = self
            .state
            .compare_exchange(2, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        self.changed(changed)
    }

    /// Tells the listener of a change, if there was one.
    fn changed(&self, changed: bool) -> bool {
        if changed {
            let on_change = self
                .on_change
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(f) = on_change {
                f();
            }
        }
        changed
    }
}

/// A sync pass starting or ending, from the sync worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// A pass started.
    Started,
    /// A pass ended. Its status comes just before, in an
    /// [`super::worker::Event::Status`].
    Ended {
        /// When it ended.
        at: SystemTime,
        /// Whether it read the lists and stopped on no error.
        ok: bool,
        /// Whether its calls reached the tracker.
        reach: Reach,
        /// When it will be tried again, after a failure that may pass.
        retry_in: Option<Duration>,
    },
}

/// What the UI knows of sync passes beyond the outbox counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncActivity {
    /// A pass runs now.
    pub running: bool,
    /// When a pass last ended well.
    pub last_ok: Option<SystemTime>,
    /// When the next retry is due, after a failed pass.
    pub retry_at: Option<SystemTime>,
}

impl SyncActivity {
    /// Forgets what belonged to the session that ended: the last good
    /// sync and a pending retry are the old account's. A running pass is
    /// still running.
    pub fn session_ended(&mut self) {
        *self = Self {
            running: self.running,
            ..Self::default()
        };
    }

    /// Takes one pass event.
    pub fn apply(&mut self, pass: Pass) {
        match pass {
            Pass::Started => self.running = true,
            Pass::Ended {
                at, ok, retry_in, ..
            } => {
                self.running = false;
                if ok {
                    self.last_ok = Some(at);
                }
                self.retry_at = retry_in.map(|d| at + d);
            }
        }
    }
}

/// One download, for the activity popover, as the download service
/// ([`super::downloads`]) reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    /// Stable id, for the pause button.
    pub id: u64,
    /// What is downloading, e.g. "Episode 7".
    pub name: String,
    /// Done, from 0 to 1.
    pub progress: f32,
    /// Bytes a second now.
    pub rate: u64,
    /// Peers connected.
    pub peers: u32,
    /// Whether the user paused it.
    pub paused: bool,
    /// Time left at the current rate, when the engine knows it.
    pub eta: Option<Duration>,
    /// The tracker entry it was picked for, if any: its cover is the
    /// row's.
    pub remote: Option<tracker::sync::WorkKey>,
    /// The local work it was picked for or placed into, if any: its
    /// cover stands in for the entry's.
    pub work: Option<domain::ids::WorkId>,
}

/// Why sync needs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The tracker refused the session: sign in again.
    SignInExpired,
    /// The tracker refused this many changes for good.
    Refused(usize),
}

/// The one state the indicator shows, highest priority first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Activity {
    /// Something only the user can fix. Stays until handled.
    Error(Problem),
    /// The tracker cannot be reached; this many changes wait.
    Offline {
        /// Changes waiting.
        pending: usize,
    },
    /// Downloads run.
    Downloading {
        /// How many are not paused.
        count: usize,
        /// Done over all of them, from 0 to 1.
        progress: f32,
        /// Bytes a second over all of them.
        rate: u64,
        /// Time until the last one ends, when every one knows its own.
        left: Option<Duration>,
    },
    /// Changes are on their way: a pass runs, or one is due.
    Syncing {
        /// Changes waiting.
        pending: usize,
        /// Whether a pass runs now, rather than waiting for its turn.
        running: bool,
    },
    /// Nothing to do.
    Idle {
        /// When sync last ended well; `None` when it never did, or when
        /// nobody is signed in.
        last_ok: Option<SystemTime>,
        /// Whether an account is signed in.
        signed_in: bool,
    },
}

impl Activity {
    /// The count the narrow sidebar's badge shows, if any.
    #[must_use]
    pub fn badge(&self) -> Option<usize> {
        match *self {
            Self::Syncing { pending, .. } if pending > 0 => Some(pending),
            Self::Downloading { count, .. } if count > 0 => Some(count),
            _ => None,
        }
    }
}

/// The state to show, in priority order: error > offline > downloading >
/// syncing > idle.
#[must_use]
pub fn summarize(
    status: &SyncStatus,
    sync: &SyncActivity,
    network: Network,
    downloads: &[Download],
) -> Activity {
    if status.session == SessionState::Expired {
        return Activity::Error(Problem::SignInExpired);
    }
    if status.refused > 0 {
        return Activity::Error(Problem::Refused(status.refused));
    }
    if network == Network::Offline {
        return Activity::Offline {
            pending: status.pending,
        };
    }
    let active: Vec<&Download> = downloads.iter().filter(|d| !d.paused).collect();
    if !active.is_empty() {
        #[allow(clippy::cast_precision_loss)] // A handful of downloads.
        let progress = active.iter().map(|d| d.progress).sum::<f32>() / active.len() as f32;
        return Activity::Downloading {
            count: active.len(),
            progress: progress.clamp(0.0, 1.0),
            rate: active.iter().map(|d| d.rate).sum(),
            left: active
                .iter()
                .map(|d| d.eta)
                .collect::<Option<Vec<_>>>()
                .and_then(|etas| etas.into_iter().max()),
        };
    }
    // A kept token the tracker could not check yet still has changes to
    // send.
    let signed_in = matches!(
        status.session,
        SessionState::SignedIn { .. } | SessionState::Unverified
    );
    // Nobody signed in: a pass only finds that out, so it is not syncing.
    if signed_in && (sync.running || status.pending > 0 || sync.retry_at.is_some()) {
        return Activity::Syncing {
            pending: status.pending,
            running: sync.running,
        };
    }
    Activity::Idle {
        last_ok: sync.last_ok.filter(|_| signed_in),
        signed_in,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn signed_in(pending: usize) -> SyncStatus {
        SyncStatus {
            session: SessionState::SignedIn {
                name: "example-reader".into(),
                avatar: None,
            },
            pending,
            ..SyncStatus::default()
        }
    }

    fn download(progress: f32, paused: bool) -> Download {
        Download {
            id: 1,
            name: "Episode 7".into(),
            progress,
            rate: 1000,
            peers: 3,
            paused,
            eta: None,
            remote: None,
            work: None,
        }
    }

    #[test]
    fn the_states_follow_their_priority() {
        let idle = SyncActivity::default();
        let running = SyncActivity {
            running: true,
            ..SyncActivity::default()
        };
        let online = Network::Online;
        let dl = [download(0.5, false)];

        let mut expired = signed_in(3);
        expired.session = SessionState::Expired;
        assert_eq!(
            summarize(&expired, &running, Network::Offline, &dl),
            Activity::Error(Problem::SignInExpired),
            "an error wins over everything"
        );
        let mut refused = signed_in(0);
        refused.refused = 2;
        assert_eq!(
            summarize(&refused, &idle, Network::Offline, &dl),
            Activity::Error(Problem::Refused(2))
        );
        assert_eq!(
            summarize(&signed_in(3), &running, Network::Offline, &dl),
            Activity::Offline { pending: 3 },
            "offline wins over downloads and sync"
        );
        assert!(matches!(
            summarize(&signed_in(3), &running, online, &dl),
            Activity::Downloading { count: 1, .. }
        ));
        assert_eq!(
            summarize(&signed_in(3), &running, online, &[]),
            Activity::Syncing {
                pending: 3,
                running: true
            }
        );
        assert_eq!(
            summarize(&signed_in(0), &idle, online, &[download(0.2, true)]),
            Activity::Idle {
                last_ok: None,
                signed_in: true
            },
            "paused downloads and an empty outbox are idle"
        );
    }

    #[test]
    fn waiting_changes_and_a_due_retry_count_as_syncing_only_when_signed_in() {
        let idle = SyncActivity::default();
        assert_eq!(
            summarize(&signed_in(2), &idle, Network::Unknown, &[]),
            Activity::Syncing {
                pending: 2,
                running: false
            }
        );
        let mut out = signed_in(2);
        out.session = SessionState::SignedOut;
        assert_eq!(
            summarize(&out, &idle, Network::Online, &[]),
            Activity::Idle {
                last_ok: None,
                signed_in: false
            }
        );
    }

    #[test]
    fn a_pass_without_a_session_is_not_syncing() {
        let running = SyncActivity {
            running: true,
            ..SyncActivity::default()
        };
        let mut out = signed_in(0);
        out.session = SessionState::SignedOut;
        assert!(matches!(
            summarize(&out, &running, Network::Online, &[]),
            Activity::Idle {
                signed_in: false,
                ..
            }
        ));
    }

    #[test]
    fn downloads_tell_the_time_left_only_when_each_knows_its_own() {
        let mut a = download(0.4, false);
        a.eta = Some(Duration::from_mins(3));
        let mut b = download(0.8, false);
        b.eta = Some(Duration::from_mins(7));
        let left = |d: &[Download]| match summarize(
            &signed_in(0),
            &SyncActivity::default(),
            Network::Online,
            d,
        ) {
            Activity::Downloading { left, .. } => left,
            other => panic!("{other:?}"),
        };
        assert_eq!(left(&[a.clone(), b]), Some(Duration::from_mins(7)));
        assert_eq!(left(&[a, download(0.1, false)]), None);
    }

    #[test]
    fn an_ended_session_forgets_its_last_sync_and_retry() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let mut sync = SyncActivity::default();
        sync.apply(Pass::Ended {
            at,
            ok: true,
            reach: Reach::Answered,
            retry_in: Some(Duration::from_mins(1)),
        });
        sync.apply(Pass::Started);
        sync.session_ended();
        assert_eq!(
            sync,
            SyncActivity {
                running: true,
                last_ok: None,
                retry_at: None
            }
        );
    }

    #[test]
    fn a_pass_records_its_end_and_when_it_retries() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let mut sync = SyncActivity::default();
        sync.apply(Pass::Started);
        assert!(sync.running);
        sync.apply(Pass::Ended {
            at,
            ok: true,
            reach: Reach::Answered,
            retry_in: None,
        });
        assert_eq!(
            sync,
            SyncActivity {
                running: false,
                last_ok: Some(at),
                retry_at: None
            }
        );
        let later = at + Duration::from_secs(60);
        sync.apply(Pass::Ended {
            at: later,
            ok: false,
            reach: Reach::Unreachable,
            retry_in: Some(Duration::from_secs(60)),
        });
        assert_eq!(sync.last_ok, Some(at), "a failure keeps the last success");
        assert_eq!(sync.retry_at, Some(later + Duration::from_secs(60)));
    }

    #[test]
    fn connectivity_follows_the_latest_call_and_tells_only_of_changes() {
        let net = Connectivity::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        net.on_change(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(net.get(), Network::Unknown);
        assert!(!net.report(Reach::NotTried));
        assert!(net.report(Reach::Unreachable));
        assert!(!net.report(Reach::Unreachable));
        assert_eq!(net.get(), Network::Offline);
        assert!(net.report(Reach::Answered));
        assert_eq!(net.get(), Network::Online);
        assert!(!net.forget_offline(), "online stays online");
        assert_eq!(net.get(), Network::Online);
        net.report(Reach::Unreachable);
        assert!(!net.report(Reach::NotTried), "a call that asked nothing");
        assert_eq!(net.get(), Network::Offline);
        assert!(net.forget_offline(), "an unchecked offline is forgotten");
        assert_eq!(net.get(), Network::Unknown);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn only_a_transport_failure_is_unreachable() {
        let down: Result<(), _> = Err(tracker::Error::Transport("timed out".into()));
        assert_eq!(Reach::of(&down), Reach::Unreachable);
        let busy: Result<(), _> = Err(tracker::Error::RateLimited { retry_in: None });
        assert_eq!(Reach::of(&busy), Reach::Answered, "a refusal is an answer");
        assert_eq!(Reach::of(&Ok::<_, tracker::Error>(())), Reach::Answered);
        let unsent: Result<(), _> = Err(tracker::Error::Unsupported("genres"));
        assert_eq!(Reach::of(&unsent), Reach::NotTried, "nothing went out");
    }
}
