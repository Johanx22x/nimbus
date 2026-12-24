// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Single instance and link handoff on Windows: a named pipe in place of
//! the session bus and the Unix socket ([`super::instance`]).
//!
//! The pipe is `\\.\pipe\<app id>-instance-<user SID>`. The first launch
//! makes it, open to this user alone and never from another machine
//! (`winsys::InstancePipe`); a later launch finds it taken, checks that
//! a process of this user serves it (`winsys::connect_instance`), sends
//! its links as the socket's message ([`super::handoff`]) followed by an
//! empty line, waits for `ok` and exits. A pipe of that name served by
//! another user gets nothing: that launch runs alone, as one without a
//! bus and a runtime folder does on Linux.
//!
//! Windows never asks GPUI to open links (its `on_open_urls` is never
//! called there), so a `nimbus://` link reaches Nimbus only as an
//! argument of a launch, and through this pipe.

use std::{
    io::{self, Read, Write},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use winsys::{InstancePipe, Pipe};

use super::handoff::{IO_TIMEOUT, MAX_MESSAGE, read_request, write_request};
use super::instance::{
    EventSink, InstanceConfig, InstanceError, PrimaryInstance, Request, Startup, deliver,
};

/// The running instance's side: serves the pipe until dropped.
pub struct PipeServer {
    pipe: Arc<InstancePipe>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        // The thread ends at its next accept; one serving a client is
        // done within `IO_TIMEOUT`. Waited for, so that once this is
        // gone the pipe is too and the next launch can make it.
        self.pipe.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The pipe's name for `app_id` and this user: only letters, digits and
/// dashes, as `winsys` takes them.
///
/// # Errors
///
/// When this user's SID cannot be read.
pub fn pipe_name(app_id: &str) -> io::Result<String> {
    let app: String = app_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Ok(format!("{app}-instance-{}", winsys::current_user_sid()?))
}

/// Becomes the running instance, or hands `request` to the one that is.
pub(super) fn start_once(
    config: &InstanceConfig,
    request: Request,
    sink: &EventSink,
) -> Result<Startup, InstanceError> {
    let alone = |request: Request| {
        deliver(request, sink);
        Ok(Startup::Primary(PrimaryInstance { pipe: None }))
    };
    let name = match pipe_name(&config.app_id) {
        Ok(name) => name,
        Err(err) => {
            tracing::warn!("no instance pipe ({err}): running without single instance");
            return alone(request);
        }
    };
    match InstancePipe::create(&name) {
        Ok(Some(pipe)) => match serve(pipe, sink.clone()) {
            Ok(server) => {
                deliver(request, sink);
                Ok(Startup::Primary(PrimaryInstance { pipe: Some(server) }))
            }
            Err(err) => {
                tracing::warn!(
                    "instance pipe unavailable ({err}): running without single instance"
                );
                alone(request)
            }
        },
        Ok(None) => match send(&name, &request) {
            Ok(()) => Ok(Startup::HandedOff),
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                tracing::warn!("{err}: running without single instance");
                alone(request)
            }
            Err(err) => Err(InstanceError::Handoff(err.to_string())),
        },
        Err(err) => {
            tracing::warn!("instance pipe unavailable ({err}): running without single instance");
            alone(request)
        }
    }
}

/// Serves `pipe` on a thread of its own until the server is dropped.
fn serve(pipe: InstancePipe, sink: EventSink) -> io::Result<PipeServer> {
    let pipe = Arc::new(pipe);
    let serving = Arc::clone(&pipe);
    let thread = thread::Builder::new()
        .name("instance-pipe".into())
        .spawn(move || accept_loop(&serving, &sink))?;
    Ok(PipeServer {
        pipe,
        thread: Some(thread),
    })
}

fn accept_loop(pipe: &InstancePipe, sink: &EventSink) {
    let mut failures: u32 = 0;
    loop {
        match pipe.accept() {
            Ok(None) => return,
            Ok(Some(client)) => {
                failures = 0;
                if let Err(err) = serve_one(client, sink) {
                    tracing::warn!("instance pipe: refused a message: {err}");
                }
            }
            Err(err) => {
                if failures == 0 {
                    tracing::warn!("instance pipe: accept failed ({err}); backing off");
                }
                failures += 1;
                thread::sleep(
                    ACCEPT_BACKOFF_MIN
                        .saturating_mul(1 << failures.min(7))
                        .min(ACCEPT_BACKOFF_MAX),
                );
            }
        }
    }
}

const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(10);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

fn serve_one(mut client: Pipe, sink: &EventSink) -> io::Result<()> {
    client.set_write_timeout(Some(IO_TIMEOUT));
    let message = read_message(&mut client, IO_TIMEOUT)?;
    let request = read_request(message.as_slice())?;
    deliver(request, sink);
    client.write_all(b"ok\n")?;
    // Until the launch has read the answer and gone, so closing our end
    // cannot drop it unread.
    client.set_read_timeout(Some(IO_TIMEOUT));
    let _ = client.read(&mut [0u8; 1]);
    Ok(())
}

/// Reads one message: lines up to an empty one, all of it within
/// `budget` and [`MAX_MESSAGE`]. A pipe has no half close, so the empty
/// line ends the message where the socket's end of stream does.
fn read_message(client: &mut Pipe, budget: Duration) -> io::Result<Vec<u8>> {
    let end = Instant::now() + budget;
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut message = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the message took too long",
            ));
        }
        client.set_read_timeout(Some(left));
        let n = client.read(&mut buf).map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                io::Error::new(io::ErrorKind::TimedOut, "the message took too long")
            } else {
                e
            }
        })?;
        if n == 0 {
            return Err(invalid("the message ended early"));
        }
        message.extend_from_slice(&buf[..n]);
        if let Some(at) = message.windows(2).position(|w| w == b"\n\n") {
            if at + 2 != message.len() {
                return Err(invalid("data after the message"));
            }
            message.truncate(at + 1);
            return Ok(message);
        }
        if message.len() as u64 > MAX_MESSAGE + 1 {
            return Err(invalid("message too large"));
        }
    }
}

/// Sends `request` to the running instance on the pipe `name` and waits
/// for its answer.
///
/// # Errors
///
/// When no instance serves it, another user does, or it does not
/// confirm.
pub fn send(name: &str, request: &Request) -> io::Result<()> {
    let mut client = winsys::connect_instance(name, IO_TIMEOUT)?;
    client.set_read_timeout(Some(IO_TIMEOUT));
    client.set_write_timeout(Some(IO_TIMEOUT));
    let mut message = write_request(request)?;
    message.push('\n');
    client.write_all(message.as_bytes())?;
    // Exactly the answer's length: the instance keeps its end open until
    // this one closes, so reading to the end would wait out its timeout.
    let mut answer = [0u8; 3];
    client.read_exact(&mut answer)?;
    if &answer == b"ok\n" {
        Ok(())
    } else {
        Err(io::Error::other("the running instance did not confirm"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use domain::product;

    use super::*;
    use crate::desktop::handoff::header;
    use crate::desktop::instance::{Bus, InstanceEvent, start};

    fn channel_sink() -> (EventSink, mpsc::Receiver<InstanceEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        (
            Arc::new(move |event| {
                let _ = tx.lock().unwrap().send(event);
            }),
            rx,
        )
    }

    /// An app id of this test's own, so tests never meet each other or
    /// a running Nimbus.
    fn config(test: &str) -> InstanceConfig {
        InstanceConfig {
            app_id: format!("nimbus.test.{test}.{}", std::process::id()),
            bus: Bus::None,
            runtime_dir: None,
        }
    }

    fn next(events: &mpsc::Receiver<InstanceEvent>) -> InstanceEvent {
        events.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn activated(events: &mpsc::Receiver<InstanceEvent>) {
        match next(events) {
            InstanceEvent::Activate { .. } => {}
            other => panic!("expected Activate, got {other:?}"),
        }
    }

    #[test]
    fn a_second_launch_hands_its_link_to_the_first_and_exits() {
        let config = config("handoff");
        let (sink, events) = channel_sink();
        let Startup::Primary(primary) = start(&config, Request::default(), &sink).unwrap() else {
            panic!("the first launch must run");
        };
        assert!(primary.serves_socket());
        activated(&events);

        let link = format!("{}://auth?code=x&state=y", product::URI_SCHEME);
        let request = Request {
            uris: vec![link.clone(), "https://elsewhere".into()],
            activation_token: None,
        };
        let (other_sink, other_events) = channel_sink();
        assert!(matches!(
            start(&config, request, &other_sink).unwrap(),
            Startup::HandedOff
        ));
        match next(&events) {
            InstanceEvent::Open { uris, rejected, .. } => {
                assert_eq!(uris.len(), 1);
                assert_eq!(uris[0].expose(), link);
                assert_eq!(rejected.len(), 1, "the https link must be refused");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(other_events.try_recv().is_err(), "the second runs nothing");

        // A plain launch activates the first.
        assert!(matches!(
            start(&config, Request::default(), &other_sink).unwrap(),
            Startup::HandedOff
        ));
        activated(&events);

        // Once the first is gone, a launch runs itself.
        drop(primary);
        let (sink, _) = channel_sink();
        assert!(matches!(
            start(&config, Request::default(), &sink).unwrap(),
            Startup::Primary(_)
        ));
    }

    #[test]
    fn a_bad_message_is_refused_and_the_next_launch_still_served() {
        let config = config("refuse");
        let name = pipe_name(&config.app_id).unwrap();
        let (sink, events) = channel_sink();
        let Ok(Startup::Primary(_primary)) = start(&config, Request::default(), &sink) else {
            panic!("the first launch must run");
        };
        activated(&events);
        for bad in [
            "something-else 1\nopen x\n\n".to_owned(),
            // No empty line: the message never ends.
            format!("{}\nopen x\n", header()),
            // More after the end.
            format!("{}\n\nopen x\n\n", header()),
        ] {
            let mut client = winsys::connect_instance(&name, IO_TIMEOUT).unwrap();
            client.write_all(bad.as_bytes()).unwrap();
            client.set_read_timeout(Some(Duration::from_secs(5)));
            let mut answer = String::new();
            let _ = (&mut client).take(16).read_to_string(&mut answer);
            assert_ne!(answer, "ok\n", "{bad:?}");
        }
        assert!(events.try_recv().is_err(), "nothing delivered");
        send(&name, &Request::default()).unwrap();
        activated(&events);
    }

    #[test]
    fn the_name_is_the_app_and_the_user() {
        let name = pipe_name("io.example.App").unwrap();
        let sid = winsys::current_user_sid().unwrap();
        assert_eq!(name, format!("io-example-App-instance-{sid}"));
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    }
}
