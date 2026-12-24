// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory transport, a clock that moves on demand, and generated
//! images.

use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use crate::{
    error::Error,
    fetcher::Clock,
    sniff::MediaType,
    transport::{Request, Response, Transport},
};

/// `len` bytes that start with `media`'s signature; the rest is a
/// deterministic pattern. Only the first bytes are ever inspected.
pub(crate) fn image(media: MediaType, len: usize) -> Vec<u8> {
    let mut v: Vec<u8> = match media {
        MediaType::Jpeg => vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0, 1,
        ],
        MediaType::Png => b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec(),
        MediaType::WebP => {
            let mut h = b"RIFF".to_vec();
            h.extend_from_slice(&u32::try_from(len.saturating_sub(8)).unwrap().to_le_bytes());
            h.extend_from_slice(b"WEBPVP8 ");
            h
        }
        MediaType::Gif => b"GIF89a\x01\x00\x01\x00\x80\x00".to_vec(),
    };
    let mut x: u32 = 0x1234_5678;
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        v.push(x.to_le_bytes()[0]);
    }
    v.truncate(len.max(12));
    v
}

/// One scripted answer.
pub(crate) enum Step {
    Reply(Canned),
    Fail(fn() -> Error),
}

pub(crate) struct Canned {
    pub status: u16,
    pub location: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_length: Option<u64>,
    pub body: Body,
    pub delay: Duration,
    /// Waits (up to 5 s) until this many calls share the counter, then
    /// answers; fails with a timeout if they never meet.
    pub meet: Option<(Arc<AtomicUsize>, usize)>,
}

pub(crate) enum Body {
    Bytes(Vec<u8>),
    /// `prefix`, then `len` more bytes of zeros, produced lazily.
    Endless {
        prefix: Vec<u8>,
        len: u64,
    },
    /// Panics if read: for limits that must act before the body.
    Untouchable,
    /// `prefix`, then one byte every `every`, `count` times.
    Drip {
        prefix: Vec<u8>,
        every: Duration,
        count: usize,
    },
}

impl Canned {
    pub fn ok(bytes: Vec<u8>) -> Self {
        Self {
            status: 200,
            location: None,
            etag: None,
            last_modified: None,
            content_length: Some(bytes.len() as u64),
            body: Body::Bytes(bytes),
            delay: Duration::ZERO,
            meet: None,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            content_length: None,
            ..Self::ok(Vec::new())
        }
    }

    pub fn redirect(to: &str) -> Self {
        Self {
            location: Some(to.to_owned()),
            ..Self::status(302)
        }
    }

    pub fn etag(mut self, v: &str) -> Self {
        self.etag = Some(v.to_owned());
        self
    }

    pub fn last_modified(mut self, v: &str) -> Self {
        self.last_modified = Some(v.to_owned());
        self
    }

    pub fn length(mut self, n: Option<u64>) -> Self {
        self.content_length = n;
        self
    }

    pub fn delayed(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }
}

impl From<Canned> for Step {
    fn from(c: Canned) -> Self {
        Self::Reply(c)
    }
}

/// What the fetcher asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub url: String,
    pub if_none_match: Option<String>,
    pub if_modified_since: Option<String>,
}

/// Answers with the scripted steps in order; an unscripted call fails the
/// test.
#[derive(Clone, Default)]
pub(crate) struct Mock {
    steps: Arc<Mutex<VecDeque<Step>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        let m = Self::default();
        m.push(steps);
        m
    }

    pub fn push(&self, steps: impl IntoIterator<Item = Step>) {
        self.steps.lock().unwrap().extend(steps);
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Transport for Mock {
    fn get(&self, req: &Request<'_>) -> Result<Response, Error> {
        self.seen.lock().unwrap().push(Seen {
            url: req.url.to_owned(),
            if_none_match: req.if_none_match.map(str::to_owned),
            if_modified_since: req.if_modified_since.map(str::to_owned),
        });
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unscripted request for {}", req.url));
        let c = match step {
            Step::Reply(c) => c,
            Step::Fail(f) => return Err(f()),
        };
        thread::sleep(c.delay);
        if let Some((count, n)) = &c.meet {
            count.fetch_add(1, Ordering::SeqCst);
            let started = std::time::Instant::now();
            while count.load(Ordering::SeqCst) < *n {
                if started.elapsed() > Duration::from_secs(5) {
                    return Err(Error::Timeout);
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        let body: Box<dyn Read + Send> = match c.body {
            Body::Bytes(b) => Box::new(io::Cursor::new(b)),
            Body::Endless { prefix, len } => {
                Box::new(io::Cursor::new(prefix).chain(io::repeat(0).take(len)))
            }
            Body::Untouchable => Box::new(Untouchable),
            Body::Drip {
                prefix,
                every,
                count,
            } => Box::new(io::Cursor::new(prefix).chain(Drip { every, count })),
        };
        Ok(Response {
            status: c.status,
            location: c.location,
            etag: c.etag,
            last_modified: c.last_modified,
            content_length: c.content_length,
            body,
        })
    }
}

struct Drip {
    every: Duration,
    count: usize,
}

impl Read for Drip {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.count == 0 || buf.is_empty() {
            return Ok(0);
        }
        thread::sleep(self.every);
        self.count -= 1;
        buf[0] = 0;
        Ok(1)
    }
}

struct Untouchable;

impl Read for Untouchable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        panic!("the body was read")
    }
}

/// Seconds since the epoch, moved by hand.
#[derive(Clone)]
pub(crate) struct FakeClock(Arc<AtomicU64>);

impl FakeClock {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU64::new(1_800_000_000)))
    }

    pub fn advance(&self, d: Duration) {
        self.0.fetch_add(d.as_secs(), Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// One scripted connection of [`Server`]: what to write after reading the
/// request head.
pub(crate) type Script = Box<dyn FnOnce(&mut TcpStream) + Send>;

/// A script that writes `raw` and closes.
pub(crate) fn reply(raw: impl Into<String>) -> Script {
    let raw = raw.into();
    Box::new(move |s| {
        let _ = s.write_all(raw.as_bytes());
    })
}

/// A plain HTTP/1.1 server on 127.0.0.1 that runs the next script for each
/// connection, on its own thread, and records each request head, in lower
/// case. A connection
/// with no script left is closed.
pub(crate) struct Server {
    port: u16,
    scripts: Arc<Mutex<VecDeque<Script>>>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn start(scripts: Vec<Script>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Self {
            port,
            scripts: Arc::new(Mutex::new(scripts.into())),
            heads: Arc::new(Mutex::new(Vec::new())),
        };
        let (queue, recorded) = (server.scripts.clone(), server.heads.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line.to_ascii_lowercase());
                }
                recorded.lock().unwrap().push(head);
                let next = queue.lock().unwrap().pop_front();
                if let Some(script) = next {
                    // A stalling script must not hold up the next client.
                    thread::spawn(move || script(&mut stream));
                }
            }
        });
        server
    }

    pub fn push(&self, scripts: Vec<Script>) {
        self.scripts.lock().unwrap().extend(scripts);
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }
}
