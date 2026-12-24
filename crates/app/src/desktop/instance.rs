// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Single instance and link handoff (ADR 0006, "Handoff").
//!
//! The first process owns the bus name [`domain::product::APP_ID`] and
//! implements `org.freedesktop.Application`, which is what
//! `DBusActivatable=true` launchers and `gio open` call. A later launch
//! finds the name taken, calls `Open` (or `Activate`) on the owner and
//! exits, so a login redirect travels over the session bus and never sits
//! in a process's argv.
//!
//! Without a session bus, the lock file and Unix socket in
//! [`super::socket`] do the same job. The running instance serves both, so
//! a launch that cannot reach the bus still finds it.
//!
//! On Windows a named pipe of this user's does both jobs instead
//! (`super::pipe`).

use std::{fmt, path::PathBuf, sync::Arc, time::Duration};

#[cfg(unix)]
use std::collections::HashMap;

#[cfg(unix)]
use zbus::{
    blocking::{Connection, connection},
    fdo::{RequestNameFlags, RequestNameReply},
    names::WellKnownName,
    zvariant::{OwnedValue, Value},
};

#[cfg(unix)]
use super::socket::{self, SocketPaths, SocketServer};
use super::uri::{AppUri, UriError};

/// The most links one `Open` call may carry. A launch passes the few the
/// desktop gives it; more is a caller flooding the running instance. The
/// socket has the same bound through its line limit.
pub const MAX_LINKS: usize = 64;

/// D-Bus calls give up after this, so a hung instance cannot hang a launch.
#[cfg(unix)]
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// What one launch asks of the running instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// Links from the command line, not validated yet: the running instance
    /// validates them, so feedback appears there (spike S4, finding 14).
    pub uris: Vec<String>,
    /// The launcher's activation token (`XDG_ACTIVATION_TOKEN`), if any.
    pub activation_token: Option<String>,
}

/// What reaches the running instance.
#[derive(Debug)]
pub enum InstanceEvent {
    /// Show the window.
    Activate {
        /// The launcher's activation token, to raise the window with.
        activation_token: Option<String>,
    },
    /// Show the window and handle these links.
    Open {
        /// The links that passed validation.
        uris: Vec<AppUri>,
        /// Why the others were refused, for a notice in the UI.
        rejected: Vec<UriError>,
        /// The launcher's activation token.
        activation_token: Option<String>,
    },
    /// `ActivateAction` from the desktop. No actions are exported yet.
    Action {
        /// The action's name.
        name: String,
    },
}

/// Where events for the running instance go. Called from bus and socket
/// threads, never from the UI thread.
pub type EventSink = Arc<dyn Fn(InstanceEvent) + Send + Sync>;

/// Validates a request and passes it on as one event.
pub fn deliver(request: Request, sink: &EventSink) {
    let Request {
        uris,
        activation_token,
    } = request;
    if uris.is_empty() {
        sink(InstanceEvent::Activate { activation_token });
        return;
    }
    let (mut valid, mut rejected) = (Vec::new(), Vec::new());
    for raw in &uris {
        match AppUri::parse(raw) {
            Ok(uri) => valid.push(uri),
            Err(err) => {
                tracing::warn!("refused a link: {err}");
                rejected.push(err);
            }
        }
    }
    sink(InstanceEvent::Open {
        uris: valid,
        rejected,
        activation_token,
    });
}

/// Which session bus to use. Windows has none: it is not used there.
#[derive(Clone, Debug)]
pub enum Bus {
    /// The user's session bus.
    Session,
    /// A bus at this address (tests use a private `dbus-daemon`).
    Address(String),
    /// No bus: use the socket only.
    None,
}

/// How to find other instances.
#[derive(Clone, Debug)]
pub struct InstanceConfig {
    /// The bus name and the base of the object path.
    pub app_id: String,
    /// The bus to own the name on.
    pub bus: Bus,
    /// `$XDG_RUNTIME_DIR`, for the socket fallback. `None` disables it.
    /// Not used on Windows.
    pub runtime_dir: Option<PathBuf>,
}

/// The outcome of [`start`].
pub enum Startup {
    /// This process is the running instance. Keep the value alive.
    Primary(PrimaryInstance),
    /// Another instance took the request; this process should exit.
    HandedOff,
}

/// Holds the bus name and the socket (the pipe on Windows). Dropping it
/// releases both.
pub struct PrimaryInstance {
    // Fields drop in order: the socket lock goes before the bus name, so a
    // launch that wins the name finds the lock free.
    #[cfg(unix)]
    socket: Option<SocketServer>,
    #[cfg(unix)]
    bus: Option<Connection>,
    #[cfg(windows)]
    pub(super) pipe: Option<super::pipe::PipeServer>,
}

impl PrimaryInstance {
    /// Whether the bus name is held (false when only the socket works,
    /// and always on Windows).
    #[must_use]
    pub fn owns_bus_name(&self) -> bool {
        #[cfg(unix)]
        return self.bus.is_some();
        #[cfg(windows)]
        return false;
    }

    /// Whether the socket fallback (the pipe on Windows) is served.
    #[must_use]
    pub fn serves_socket(&self) -> bool {
        #[cfg(unix)]
        return self.socket.is_some();
        #[cfg(windows)]
        return self.pipe.is_some();
    }
}

/// Why neither the bus nor the socket could settle who runs.
#[derive(Debug)]
pub enum InstanceError {
    /// Another instance runs, but the request could not be handed over.
    Handoff(String),
}

impl fmt::Display for InstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handoff(why) => write!(f, "could not reach the running instance: {why}"),
        }
    }
}

impl std::error::Error for InstanceError {}

/// The object path for an application id, as `org.freedesktop.Application`
/// specifies: dots become slashes, dashes become underscores.
#[cfg(unix)]
#[must_use]
pub fn object_path(app_id: &str) -> String {
    format!("/{}", app_id.replace('.', "/").replace('-', "_"))
}

/// Becomes the running instance, or hands `request` to the one that is.
/// As the running instance, `request` is delivered to `sink` like any other.
///
/// # Errors
///
/// Fails only when another instance exists and cannot be reached. A missing
/// bus or runtime directory is not an error: the app then runs alone.
pub fn start(
    config: &InstanceConfig,
    request: Request,
    sink: &EventSink,
) -> Result<Startup, InstanceError> {
    // A hand-off fails when the running instance quits between our check
    // and our call. Trying again then makes this one the running instance.
    for _ in 1..HANDOFF_ATTEMPTS {
        match start_once(config, request.clone(), sink) {
            Err(err) => {
                tracing::info!("{err}; trying again");
                std::thread::sleep(HANDOFF_RETRY_DELAY);
            }
            outcome => return outcome,
        }
    }
    start_once(config, request, sink)
}

/// How many times [`start`] tries before giving up on a hand-off.
const HANDOFF_ATTEMPTS: u32 = 3;
/// The pause between those tries.
const HANDOFF_RETRY_DELAY: Duration = Duration::from_millis(100);

#[cfg(windows)]
use super::pipe::start_once;

#[cfg(unix)]
fn start_once(
    config: &InstanceConfig,
    request: Request,
    sink: &EventSink,
) -> Result<Startup, InstanceError> {
    let paths = config.runtime_dir.as_deref().map(SocketPaths::new);
    match connect(&config.bus) {
        Ok(Some(conn)) => match own_name(&conn, &config.app_id, sink) {
            Ok(true) => {
                let socket = match paths.as_ref().map(|p| socket::try_serve(p, sink.clone())) {
                    Some(Ok(Some(server))) => Some(server),
                    Some(Ok(None)) => {
                        // A bus-less instance holds the lock: it is the one
                        // running. Leave the name and hand over to it.
                        drop(conn);
                        return hand_over_socket(paths.as_ref(), &request);
                    }
                    Some(Err(err)) => {
                        tracing::warn!("instance socket unavailable: {err}");
                        None
                    }
                    None => None,
                };
                deliver(request, sink);
                return Ok(Startup::Primary(PrimaryInstance {
                    bus: Some(conn),
                    socket,
                }));
            }
            Ok(false) => match call_owner(&conn, &config.app_id, &request) {
                Ok(()) => return Ok(Startup::HandedOff),
                Err(err) => {
                    tracing::warn!("handoff over D-Bus failed: {err}; trying the socket");
                    return hand_over_socket(paths.as_ref(), &request);
                }
            },
            Err(err) => tracing::warn!("could not own the bus name: {err}"),
        },
        Ok(None) => {}
        Err(err) => tracing::info!("no session bus ({err}); using the instance socket"),
    }

    // No usable bus: the lock file decides.
    let Some(paths) = paths else {
        tracing::warn!("no bus and no runtime directory: running without single instance");
        deliver(request, sink);
        return Ok(Startup::Primary(PrimaryInstance {
            bus: None,
            socket: None,
        }));
    };
    match socket::try_serve(&paths, sink.clone()) {
        Ok(Some(server)) => {
            deliver(request, sink);
            Ok(Startup::Primary(PrimaryInstance {
                bus: None,
                socket: Some(server),
            }))
        }
        Ok(None) => hand_over_socket(Some(&paths), &request),
        Err(err) => {
            tracing::warn!("instance socket unavailable ({err}): running without single instance");
            deliver(request, sink);
            Ok(Startup::Primary(PrimaryInstance {
                bus: None,
                socket: None,
            }))
        }
    }
}

#[cfg(unix)]
fn hand_over_socket(
    paths: Option<&SocketPaths>,
    request: &Request,
) -> Result<Startup, InstanceError> {
    let paths = paths.ok_or_else(|| InstanceError::Handoff("no runtime directory".into()))?;
    socket::send(paths, request)
        .map(|()| Startup::HandedOff)
        .map_err(|err| InstanceError::Handoff(err.to_string()))
}

#[cfg(unix)]
fn connect(bus: &Bus) -> zbus::Result<Option<Connection>> {
    let builder = match bus {
        Bus::Session => connection::Builder::session()?,
        Bus::Address(address) => connection::Builder::address(address.as_str())?,
        Bus::None => return Ok(None),
    };
    builder.method_timeout(CALL_TIMEOUT).build().map(Some)
}

#[cfg(unix)]
/// Serves the interface, then asks for the name. Serving first means a call
/// that arrives as soon as the name is ours is answered.
fn own_name(conn: &Connection, app_id: &str, sink: &EventSink) -> zbus::Result<bool> {
    let name = WellKnownName::try_from(app_id)?;
    conn.object_server().at(
        object_path(app_id),
        Application {
            sink: Arc::clone(sink),
        },
    )?;
    match conn.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        // zbus reports `Exists` as this error.
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) | Err(zbus::Error::NameTaken) => {
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn call_owner(conn: &Connection, app_id: &str, request: &Request) -> zbus::Result<()> {
    let mut platform_data: HashMap<&str, Value<'_>> = HashMap::new();
    if let Some(token) = &request.activation_token {
        platform_data.insert("activation-token", Value::from(token.as_str()));
    }
    let path = object_path(app_id);
    if request.uris.is_empty() {
        conn.call_method(
            Some(app_id),
            path.as_str(),
            Some(INTERFACE),
            "Activate",
            &(platform_data,),
        )?;
    } else {
        conn.call_method(
            Some(app_id),
            path.as_str(),
            Some(INTERFACE),
            "Open",
            &(&request.uris, platform_data),
        )?;
    }
    Ok(())
}

#[cfg(unix)]
const INTERFACE: &str = "org.freedesktop.Application";

#[cfg(unix)]
/// The exported `org.freedesktop.Application` object.
struct Application {
    sink: EventSink,
}

#[cfg(unix)]
fn activation_token(platform_data: &HashMap<String, OwnedValue>) -> Option<String> {
    ["activation-token", "desktop-startup-id"]
        .iter()
        .find_map(|key| String::try_from(platform_data.get(*key)?.try_clone().ok()?).ok())
}

#[cfg(unix)]
#[zbus::interface(name = "org.freedesktop.Application")]
impl Application {
    // zbus hands arguments over by value.
    #[allow(clippy::needless_pass_by_value)]
    fn activate(&self, platform_data: HashMap<String, OwnedValue>) {
        deliver(
            Request {
                uris: Vec::new(),
                activation_token: activation_token(&platform_data),
            },
            &self.sink,
        );
    }

    #[allow(clippy::needless_pass_by_value)]
    fn open(
        &self,
        uris: Vec<String>,
        platform_data: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        if uris.len() > MAX_LINKS {
            tracing::warn!("refused an Open call with {} links", uris.len());
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "at most {MAX_LINKS} links per call"
            )));
        }
        deliver(
            Request {
                uris,
                activation_token: activation_token(&platform_data),
            },
            &self.sink,
        );
        Ok(())
    }

    fn activate_action(
        &self,
        action_name: String,
        parameter: Vec<OwnedValue>,
        platform_data: HashMap<String, OwnedValue>,
    ) {
        // Named without underscores: introspection shows these names.
        let _ = (parameter, platform_data);
        (self.sink)(InstanceEvent::Action { name: action_name });
    }
}

// Two instances on a private session bus.
#[cfg(all(test, unix))]
mod tests;
