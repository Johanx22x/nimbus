// Added by the Nimbus contributors (LOCAL-PATCH.md): not in upstream.
//
// The host application's say over tracker traffic. librqbit builds its
// HTTP client itself (no timeout, no size cap, redirects followed, proxy
// variables read, names resolved unchecked) and offers no option to
// replace it, so HTTP announces go through the installed hooks instead,
// and UDP tracker addresses are checked by them before they are used.
// With no hooks installed, neither kind of tracker is contacted.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use librqbit_core::hash_id::Id20;
use url::Url;

/// What an HTTP announce resolves to: the response body, or why there is
/// none.
pub type AnnounceFuture = Pin<Box<dyn Future<Output = anyhow::Result<Vec<u8>>> + Send>>;

/// Tracker traffic as the host application allows it. `peer_id` is the
/// session's own, so one process can run sessions with different rules.
pub trait TrackerHooks: Send + Sync {
    /// GETs `url`, a complete announce URL with its query, and returns
    /// the body of a successful response.
    fn announce(&self, peer_id: Id20, url: Url) -> AnnounceFuture;

    /// Whether a UDP tracker at `addr`, resolved from its URL, may be
    /// contacted.
    fn udp_target_allowed(&self, peer_id: Id20, addr: SocketAddr) -> bool;
}

static HOOKS: OnceLock<Arc<dyn TrackerHooks>> = OnceLock::new();

/// Installs the hooks for the rest of the process. Returns `false`, and
/// changes nothing, if hooks were already installed.
pub fn install_tracker_hooks(hooks: Arc<dyn TrackerHooks>) -> bool {
    HOOKS.set(hooks).is_ok()
}

pub(crate) fn hooks() -> anyhow::Result<&'static Arc<dyn TrackerHooks>> {
    HOOKS
        .get()
        .ok_or_else(|| anyhow::anyhow!("no tracker hooks installed"))
}
