// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A small HTTP/1.1 server on 127.0.0.1 for the fetcher's tests. Each
//! connection gets one answer and is closed. It records every request
//! and how many were in flight at once.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// One answer.
pub(crate) struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    /// Waits this long before answering.
    pub delay: Duration,
}

pub(crate) enum Body {
    Bytes(Vec<u8>),
    /// Zeros until the client gives up, with no `Content-Length`.
    Endless,
    /// The bytes one at a time, this far apart.
    Trickle(Vec<u8>, Duration),
}

impl Reply {
    pub fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: Body::Bytes(body.into()),
            delay: Duration::ZERO,
        }
    }

    pub fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Body::Bytes(Vec::new()),
            delay: Duration::ZERO,
        }
    }

    pub fn redirect(location: &str) -> Self {
        let mut r = Self::status(302);
        r.headers.push(("Location".into(), location.into()));
        r
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

type Handler = dyn Fn(&str) -> Reply + Send + Sync;

pub(crate) struct Server {
    pub addr: SocketAddr,
    /// Each request's head (request line and headers), in order.
    requests: Arc<Mutex<Vec<String>>>,
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl Server {
    /// Starts a server that answers each request target (path and
    /// query) with `handler`.
    pub fn start(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler: Arc<Handler> = Arc::new(handler);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (r, f, p) = (requests.clone(), in_flight.clone(), peak.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handler, r, f, p) = (handler.clone(), r.clone(), f.clone(), p.clone());
                thread::spawn(move || serve(stream, &*handler, &r, &f, &p));
            }
        });
        Self {
            addr,
            requests,
            in_flight,
            peak,
        }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    pub fn hits(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The most requests that were being answered at once.
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }
}

fn serve(
    stream: TcpStream,
    handler: &Handler,
    requests: &Mutex<Vec<String>>,
    in_flight: &AtomicUsize,
    peak: &AtomicUsize,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut head = String::new();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        head.push_str(&line);
        if head.len() > 64 * 1024 {
            return;
        }
    }
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    requests.lock().unwrap().push(head);
    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    peak.fetch_max(now, Ordering::SeqCst);
    let reply = handler(&target);
    thread::sleep(reply.delay);
    // Done before the reply goes out: once the client has it, it may
    // send its next request, which must not find this one still counted.
    in_flight.fetch_sub(1, Ordering::SeqCst);
    let _ = write_reply(stream, reply);
}

fn write_reply(mut stream: TcpStream, reply: Reply) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} Test\r\nConnection: close\r\n", reply.status);
    for (name, value) in &reply.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    match &reply.body {
        Body::Bytes(b) | Body::Trickle(b, _) => {
            let _ = write!(head, "Content-Length: {}\r\n", b.len());
        }
        Body::Endless => {}
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    match reply.body {
        Body::Bytes(b) => stream.write_all(&b)?,
        Body::Endless => {
            let chunk = [b'<'; 16 * 1024];
            loop {
                stream.write_all(&chunk)?;
            }
        }
        Body::Trickle(b, gap) => {
            for byte in b {
                stream.write_all(&[byte])?;
                stream.flush()?;
                thread::sleep(gap);
            }
        }
    }
    stream.flush()
}
