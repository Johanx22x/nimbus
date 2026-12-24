// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The handoff message a later launch sends the running instance over
//! the Unix socket ([`super::socket`]) or the Windows pipe
//! ([`super::pipe`]): a header line, then one line per link and the
//! activation token.

use std::{io, io::BufRead, time::Duration};

use domain::product;

use super::instance::Request;

/// The largest message accepted, and the most lines in it.
pub(super) const MAX_MESSAGE: u64 = 64 * 1024;
pub(super) const MAX_LINES: usize = 64;
/// How long one read or write may wait, and how long a client may take
/// to send its whole message: the instance serves one client at a time,
/// so a client trickling bytes must not hold the others off.
pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn header() -> String {
    format!("{}-handoff 1", product::BINARY)
}

pub(super) fn write_request(request: &Request) -> io::Result<String> {
    let mut out = header();
    out.push('\n');
    if let Some(token) = &request.activation_token {
        push_line(&mut out, "token", token)?;
    }
    for uri in &request.uris {
        push_line(&mut out, "open", uri)?;
    }
    Ok(out)
}

fn push_line(out: &mut String, key: &str, value: &str) -> io::Result<()> {
    if value.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a value contains a line break",
        ));
    }
    out.push_str(key);
    out.push(' ');
    out.push_str(value);
    out.push('\n');
    Ok(())
}

pub(super) fn read_request(reader: impl BufRead) -> io::Result<Request> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut total = 0u64;
    let mut lines = Vec::new();
    for line in reader.lines() {
        let line = line?;
        total += line.len() as u64 + 1;
        if total > MAX_MESSAGE || lines.len() >= MAX_LINES {
            return Err(invalid("message too large"));
        }
        lines.push(line);
    }
    let mut lines = lines.into_iter();
    if lines.next().as_deref() != Some(header().as_str()) {
        return Err(invalid("unknown protocol"));
    }
    let mut request = Request::default();
    for line in lines {
        match line.split_once(' ') {
            Some(("open", uri)) => request.uris.push(uri.to_owned()),
            Some(("token", token)) => request.activation_token = Some(token.to_owned()),
            _ => return Err(invalid("unknown line")),
        }
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_messages_are_refused() {
        let bad = [
            "something-else 1\nopen x\n".to_owned(),
            format!("{}\nrm -rf\n", header()),
            format!("{}\n{}", header(), "open x\n".repeat(MAX_LINES + 1)),
        ];
        for message in bad {
            assert!(read_request(message.as_bytes()).is_err(), "{message:?}");
        }
        let good = format!("{}\nopen a\nopen b\n", header());
        assert_eq!(read_request(good.as_bytes()).unwrap().uris, ["a", "b"]);
    }

    #[test]
    fn values_with_line_breaks_are_not_sent() {
        let request = Request {
            uris: vec!["a\nopen b".into()],
            activation_token: None,
        };
        assert!(write_request(&request).is_err());
    }
}
