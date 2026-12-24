// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A tiny HTTP/1.1 server on 127.0.0.1 for tests: it answers each
//! connection with the next canned response and records the request.

use std::{
    fmt::Write as _,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// One canned response.
pub(crate) struct Canned {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    delay: Option<Duration>,
}

impl Canned {
    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_owned(),
            delay: None,
        }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self {
            headers: vec![("Content-Type".into(), "text/html".into())],
            ..Self::json(status, body)
        }
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn delayed(mut self, d: Duration) -> Self {
        self.delay = Some(d);
        self
    }
}

/// What the client sent.
#[derive(Debug, Clone)]
pub(crate) struct Recorded {
    pub method: String,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }
}

pub(crate) struct FakeServer {
    port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeServer {
    /// Serves `responses` in order, one per connection, then stops
    /// accepting.
    pub fn start(responses: Vec<Canned>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        thread::spawn(move || {
            for canned in responses {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                serve(stream, &canned, &log);
            }
        });
        Self { port, requests }
    }

    /// Answers every connection with what `respond` makes of the
    /// request, until the test ends.
    pub fn respond_with(mut respond: impl FnMut(&Recorded) -> Canned + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                let Some(req) = read_request(&stream) else {
                    continue;
                };
                log.lock().unwrap().push(req.clone());
                reply(stream, &respond(&req));
            }
        });
        Self { port, requests }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, canned: &Canned, log: &Mutex<Vec<Recorded>>) -> Option<()> {
    let req = read_request(&stream)?;
    // Recorded before answering, so the client never sees a response
    // whose request is not in the log yet.
    log.lock().unwrap().push(req);
    reply(stream, canned);
    Some(())
}

fn read_request(stream: &TcpStream) -> Option<Recorded> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let method = line.split(' ').next()?.to_owned();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
    }
    let len: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Recorded {
        method,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn reply(stream: TcpStream, canned: &Canned) {
    if let Some(d) = canned.delay {
        thread::sleep(d);
    }
    let mut out = format!("HTTP/1.1 {} Canned\r\n", canned.status);
    for (k, v) in &canned.headers {
        let _ = write!(out, "{k}: {v}\r\n");
    }
    let _ = write!(
        out,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        canned.body.len()
    );
    out.push_str(&canned.body);
    let mut stream = stream;
    // The client may have given up already (timeout tests).
    let _ = stream.write_all(out.as_bytes());
}
