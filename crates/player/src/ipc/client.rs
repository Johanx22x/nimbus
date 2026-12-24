// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sending handle, the reading loop, and what they share.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use super::command::{Command, EncodeError, request_line};
use super::frame::{Frame, LineReader};
pub use super::message::ObserverId;
use super::message::{Event, Incoming, MpvError, PlaylistEntryId, parse};
use super::property::{Property, PropertyValue};
use super::{MAX_OBSERVERS, MAX_PENDING};

/// Why a command did not succeed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// [`MAX_PENDING`] requests already wait for a reply.
    #[error("too many requests are waiting for mpv")]
    Busy,
    /// [`MAX_OBSERVERS`] properties are already observed.
    #[error("too many properties are observed")]
    TooManyObservers,
    /// The connection ended, or ended before the reply came.
    #[error("the connection to mpv is closed")]
    Closed,
    /// No reply within the time given.
    #[error("mpv did not reply in time")]
    Timeout,
    /// mpv reported an error.
    #[error("mpv refused the command: {0}")]
    Mpv(MpvError),
    /// The reply's value has the wrong type or is out of range.
    #[error("mpv sent a value that does not pass the checks")]
    Rejected,
    /// The command has an argument out of range.
    #[error(transparent)]
    Encode(#[from] EncodeError),
    /// Writing the request failed.
    #[error("writing to mpv failed")]
    Io(#[source] io::Error),
}

/// What happened to lines read from mpv, since the connection began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// Lines read, counting the ones skipped below.
    pub lines: u64,
    /// Lines over [`super::MAX_LINE_BYTES`], skipped.
    pub oversized: u64,
    /// Lines that were not a JSON object, a reply or an event.
    pub malformed: u64,
    /// Events this crate does not know, dropped.
    pub unknown_events: u64,
    /// Replies to no waiting request, and property changes for no
    /// current observer or under another property's name, dropped.
    pub unmatched: u64,
    /// Values that failed the type and range checks, dropped.
    pub rejected: u64,
}

#[derive(Default)]
struct Counters {
    lines: AtomicU64,
    oversized: AtomicU64,
    malformed: AtomicU64,
    unknown_events: AtomicU64,
    unmatched: AtomicU64,
    rejected: AtomicU64,
}

impl Counters {
    fn snapshot(&self) -> Stats {
        Stats {
            lines: self.lines.load(Ordering::Relaxed),
            oversized: self.oversized.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            unknown_events: self.unknown_events.load(Ordering::Relaxed),
            unmatched: self.unmatched.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
        }
    }
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// What a reply is decoded as.
#[derive(Clone, Copy)]
enum Expect {
    /// Success or an error; `data` is ignored.
    Done,
    /// A property's value.
    Value(Property),
    /// The reply to `loadfile`: the new playlist entry's id.
    Entry,
    /// The reply to `observe_property`: on an error the observer is
    /// forgotten again.
    Observe(ObserverId),
}

type Outcome = Result<Option<PropertyValue>, Error>;

struct Waiting {
    expect: Expect,
    reply: SyncSender<Outcome>,
}

struct State {
    closed: bool,
    next_request: u64,
    pending: HashMap<u64, Waiting>,
    next_observer: u64,
    observers: HashMap<ObserverId, Property>,
    /// `observe_property` requests whose ticket was dropped before mpv
    /// answered, by request id: a refusal that comes later still has to
    /// free the observer's slot. At most one per observer.
    orphaned: HashMap<u64, ObserverId>,
}

/// The writing half, and whether a failed write may have left part of
/// a line on the stream.
struct Writer {
    out: Box<dyn Write + Send>,
    /// A write failed after an unknown number of bytes. mpv would join
    /// that fragment to the next line and refuse both, so the next
    /// request starts with a newline that ends the fragment on its own
    /// (mpv ignores an empty line).
    torn: bool,
}

struct Shared {
    writer: Mutex<Writer>,
    state: Mutex<State>,
    counters: Counters,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing here panics while holding the lock; if something did,
        // the maps are still consistent, so keep going.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        // Dropping the senders wakes every waiter with `Closed`.
        state.pending.clear();
        state.orphaned.clear();
    }
}

/// Starts a connection over a stream's reading and writing halves.
///
/// The [`EventLoop`] reads; run it on its own thread. The [`Client`]
/// writes, from any thread. Writes block for as long as `writer` does:
/// give a socket a write timeout so a stalled mpv cannot hold a sender
/// forever.
pub fn connect<R: Read, W: Write + Send + 'static>(reader: R, writer: W) -> (Client, EventLoop<R>) {
    let shared = Arc::new(Shared {
        writer: Mutex::new(Writer {
            out: Box::new(writer),
            torn: false,
        }),
        state: Mutex::new(State {
            closed: false,
            next_request: 1,
            pending: HashMap::new(),
            next_observer: 1,
            observers: HashMap::new(),
            orphaned: HashMap::new(),
        }),
        counters: Counters::default(),
    });
    (
        Client {
            shared: shared.clone(),
        },
        EventLoop {
            lines: LineReader::new(reader),
            shared,
        },
    )
}

/// Sends commands to mpv. Cheap to clone; every clone shares one
/// connection.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Sends `command` without waiting for the reply.
    ///
    /// # Errors
    ///
    /// [`Error::Encode`] for an argument out of range, [`Error::Closed`]
    /// after the connection ended, [`Error::Busy`] when
    /// [`MAX_PENDING`] requests wait already, and [`Error::Io`] when the
    /// write fails.
    pub fn send(&self, command: &Command) -> Result<Ticket, Error> {
        let expect = match command {
            Command::Get(property) => Expect::Value(*property),
            Command::LoadFile { .. } => Expect::Entry,
            _ => Expect::Done,
        };
        self.request(&command.args()?, expect)
    }

    /// Sends `command` and waits up to `timeout` for mpv to accept it.
    ///
    /// # Errors
    ///
    /// As [`Client::send`] and [`Ticket::wait`].
    pub fn run(&self, command: &Command, timeout: Duration) -> Result<(), Error> {
        self.send(command)?.wait(timeout).map(|_| ())
    }

    /// Reads `property` and waits up to `timeout` for its checked value.
    ///
    /// # Errors
    ///
    /// As [`Client::send`] and [`Ticket::wait`];
    /// [`MpvError::PropertyUnavailable`] when mpv has no value now.
    pub fn get(&self, property: Property, timeout: Duration) -> Result<PropertyValue, Error> {
        self.send(&Command::Get(property))?
            .wait(timeout)?
            .ok_or(Error::Mpv(MpvError::PropertyUnavailable))
    }

    /// Starts observing `property`: each change comes as an
    /// [`Event::PropertyChange`] with the returned id, the first one
    /// right after mpv accepts. The ticket resolves when it does; if mpv
    /// refuses, the observer is dropped again.
    ///
    /// # Errors
    ///
    /// [`Error::TooManyObservers`] when [`MAX_OBSERVERS`] are already
    /// registered, and as [`Client::send`].
    pub fn observe(&self, property: Property) -> Result<(ObserverId, Ticket), Error> {
        let id = {
            let mut state = self.shared.state();
            if state.observers.len() >= MAX_OBSERVERS {
                return Err(Error::TooManyObservers);
            }
            let id = ObserverId(state.next_observer);
            state.next_observer += 1;
            state.observers.insert(id, property);
            id
        };
        let args = vec![
            json!("observe_property"),
            json!(id.0),
            json!(property.name()),
        ];
        match self.request(&args, Expect::Observe(id)) {
            Ok(ticket) => Ok((id, ticket)),
            Err(e) => {
                self.shared.state().observers.remove(&id);
                Err(e)
            }
        }
    }

    /// Stops observing. Changes still on their way are dropped from now
    /// on.
    ///
    /// # Errors
    ///
    /// As [`Client::send`].
    pub fn unobserve(&self, id: ObserverId) -> Result<Ticket, Error> {
        {
            let mut state = self.shared.state();
            state.observers.remove(&id);
            state.orphaned.retain(|_, observer| *observer != id);
        }
        self.request(&[json!("unobserve_property"), json!(id.0)], Expect::Done)
    }

    /// The counts so far.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.shared.counters.snapshot()
    }

    /// Whether the connection has ended.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state().closed
    }

    /// How many requests wait for a reply.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.shared.state().pending.len()
    }

    /// How many observers hold a slot.
    #[cfg(test)]
    pub(crate) fn observers(&self) -> usize {
        self.shared.state().observers.len()
    }

    fn request(&self, args: &[Value], expect: Expect) -> Result<Ticket, Error> {
        let (tx, rx) = sync_channel(1);
        let id = {
            let mut state = self.shared.state();
            if state.closed {
                return Err(Error::Closed);
            }
            if state.pending.len() >= MAX_PENDING {
                return Err(Error::Busy);
            }
            let id = state.next_request;
            state.next_request += 1;
            state.pending.insert(id, Waiting { expect, reply: tx });
            id
        };
        // The ticket removes the entry again if anything below fails.
        let ticket = Ticket {
            id,
            reply: rx,
            shared: self.shared.clone(),
        };
        let mut line = request_line(args, id);
        let mut writer = self
            .shared
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if writer.torn {
            line.insert(0, b'\n');
        }
        let written = writer
            .out
            .write_all(&line)
            .and_then(|()| writer.out.flush());
        writer.torn = written.is_err();
        written.map_err(Error::Io)?;
        Ok(ticket)
    }
}

/// A request waiting for its reply. Dropping it stops waiting and frees
/// its slot.
pub struct Ticket {
    id: u64,
    reply: Receiver<Outcome>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticket")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Ticket {
    /// The `request_id` the request was sent with.
    #[must_use]
    pub fn request_id(&self) -> u64 {
        self.id
    }

    /// Waits up to `timeout` for the reply: `Some` value for
    /// [`Command::Get`] (`None` if mpv sent none), the new entry as
    /// [`PropertyValue::Entry`] for [`Command::LoadFile`] (`None` if mpv
    /// sent no valid id), `None` for the rest.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`], [`Error::Closed`] when the connection ended
    /// first, [`Error::Mpv`] when mpv refused, and [`Error::Rejected`]
    /// when the value failed the checks.
    pub fn wait(self, timeout: Duration) -> Result<Option<PropertyValue>, Error> {
        match self.reply.recv_timeout(timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(Error::Closed),
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        if let Some(Waiting {
            expect: Expect::Observe(observer),
            ..
        }) = state.pending.remove(&self.id)
        {
            state.orphaned.insert(self.id, observer);
        }
    }
}

/// Why the loop stopped.
#[derive(Debug)]
pub enum EndCause {
    /// mpv closed the stream.
    Eof,
    /// Reading failed.
    Io(io::Error),
}

/// How the connection ended.
#[derive(Debug)]
#[non_exhaustive]
pub struct Ended {
    /// Why.
    pub cause: EndCause,
    /// The final counts.
    pub stats: Stats,
}

/// Reads mpv's lines, answers waiting requests and yields events. It
/// blocks on the reader, so it gets a thread of its own.
pub struct EventLoop<R> {
    lines: LineReader<R>,
    shared: Arc<Shared>,
}

impl<R> std::fmt::Debug for EventLoop<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLoop").finish_non_exhaustive()
    }
}

impl<R: Read> EventLoop<R> {
    /// Reads until the next event, answering replies on the way.
    ///
    /// # Errors
    ///
    /// When the stream ends or fails. The connection is then closed:
    /// every waiting request gets [`Error::Closed`] and new ones are
    /// refused.
    pub fn next_event(&mut self) -> Result<Event, EndCause> {
        loop {
            let frame = match self.lines.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => return Err(self.end(EndCause::Eof)),
                Err(e) => return Err(self.end(EndCause::Io(e))),
            };
            let counters = &self.shared.counters;
            bump(&counters.lines);
            let line = match frame {
                Frame::Line(line) => line,
                Frame::TooLong => {
                    bump(&counters.oversized);
                    continue;
                }
            };
            match parse(line) {
                Incoming::Reply { id, outcome } => self.answer(id, outcome),
                Incoming::Event(event) => return Ok(event),
                Incoming::PropertyChange { id, name, data } => {
                    if let Some(event) = self.property_change(id, &name, data) {
                        return Ok(event);
                    }
                }
                Incoming::Ignored => {}
                Incoming::Unknown => bump(&counters.unknown_events),
                Incoming::Invalid => bump(&counters.malformed),
            }
        }
    }

    /// Calls `on_event` for every event until the stream ends. Replies
    /// are answered between events, so `on_event` should return quickly
    /// (hand the event to a channel).
    ///
    /// Never wait for a reply from inside `on_event` ([`Client::run`],
    /// [`Client::get`], [`Ticket::wait`]): the reply can only be read by
    /// this loop, which is busy calling `on_event`, so the wait always
    /// ends in [`Error::Timeout`]. Sending without waiting
    /// ([`Client::send`]) is fine.
    pub fn run(mut self, mut on_event: impl FnMut(Event)) -> Ended {
        loop {
            match self.next_event() {
                Ok(event) => on_event(event),
                Err(cause) => {
                    return Ended {
                        cause,
                        stats: self.shared.counters.snapshot(),
                    };
                }
            }
        }
    }

    fn end(&self, cause: EndCause) -> EndCause {
        self.shared.close();
        cause
    }

    fn answer(&self, id: u64, outcome: Result<Value, MpvError>) {
        let counters = &self.shared.counters;
        let waiting = {
            let mut state = self.shared.state();
            let Some(waiting) = state.pending.remove(&id) else {
                match state.orphaned.remove(&id) {
                    // Nobody waits any more, but a refused observer
                    // must not keep its slot.
                    Some(observer) => {
                        if outcome.is_err() {
                            state.observers.remove(&observer);
                        }
                    }
                    None => bump(&counters.unmatched),
                }
                return;
            };
            if let (Expect::Observe(observer), Err(_)) = (waiting.expect, &outcome) {
                state.observers.remove(&observer);
            }
            waiting
        };
        // Decoded without the lock, so a large list does not hold up
        // senders.
        let reply = match (waiting.expect, outcome) {
            (_, Err(e)) => Err(Error::Mpv(e)),
            (Expect::Entry, Ok(data)) => Ok(
                PlaylistEntryId::decode(data.get("playlist_entry_id")).map(PropertyValue::Entry)
            ),
            (Expect::Done | Expect::Observe(_), Ok(_)) | (Expect::Value(_), Ok(Value::Null)) => {
                Ok(None)
            }
            (Expect::Value(property), Ok(data)) => {
                let value = property.decode(&data);
                if value.is_none() {
                    bump(&counters.rejected);
                }
                value.map(Some).ok_or(Error::Rejected)
            }
        };
        // The waiter may have timed out and gone; that is fine.
        match waiting.reply.try_send(reply) {
            Ok(()) | Err(TrySendError::Disconnected(_) | TrySendError::Full(_)) => {}
        }
    }

    fn property_change(&self, id: u64, name: &str, data: Option<Value>) -> Option<Event> {
        let counters = &self.shared.counters;
        let observer = ObserverId(id);
        let property = self.shared.state().observers.get(&observer).copied();
        let Some(property) = property.filter(|p| p.name() == name) else {
            bump(&counters.unmatched);
            return None;
        };
        let value = match data {
            None => None,
            Some(data) => {
                let Some(value) = property.decode(&data) else {
                    bump(&counters.rejected);
                    return None;
                };
                Some(value)
            }
        };
        Some(Event::PropertyChange {
            observer,
            property,
            value,
        })
    }
}
