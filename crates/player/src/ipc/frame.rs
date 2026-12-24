// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! JSON-lines framing with a cap on the line length.

use std::io::{self, BufRead, BufReader, Read};

use super::MAX_LINE_BYTES;

/// The capacity a line buffer goes back to after a long line, so one
/// large reply does not pin a megabyte for the rest of the session.
const KEPT_CAPACITY: usize = 64 * 1024;

/// One frame read from the stream.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// A whole line, without its newline. It is at most the reader's
    /// cap long, and may be any bytes.
    Line(&'a [u8]),
    /// A line longer than the cap. Its bytes were skipped as they came
    /// and never held at once.
    TooLong,
}

/// Splits a byte stream into lines of at most a fixed length.
///
/// A line over the cap is reported once as [`Frame::TooLong`] when its
/// newline arrives, and reading goes on with the next line. A last line
/// without a newline is returned as it is.
#[derive(Debug)]
pub struct LineReader<R> {
    inner: BufReader<R>,
    line: Vec<u8>,
    max: usize,
    /// Inside a line that is already over the cap.
    skipping: bool,
    /// `line` holds a frame already returned.
    returned: bool,
}

impl<R: Read> LineReader<R> {
    /// Reads `inner` with lines capped at [`MAX_LINE_BYTES`].
    pub fn new(inner: R) -> Self {
        Self::with_max(inner, MAX_LINE_BYTES)
    }

    /// Reads `inner` with lines capped at `max` bytes.
    pub fn with_max(inner: R, max: usize) -> Self {
        Self {
            inner: BufReader::with_capacity(16 * 1024, inner),
            line: Vec::new(),
            max,
            skipping: false,
            returned: false,
        }
    }

    /// The next frame, or `None` at the end of the stream.
    ///
    /// # Errors
    ///
    /// The underlying reader's errors, except `Interrupted`, which is
    /// retried.
    pub fn next_frame(&mut self) -> io::Result<Option<Frame<'_>>> {
        if self.returned {
            self.line.clear();
            self.line.shrink_to(KEPT_CAPACITY);
            self.returned = false;
        }
        loop {
            let chunk = match self.inner.fill_buf() {
                Ok(chunk) => chunk,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if chunk.is_empty() {
                if self.skipping {
                    self.skipping = false;
                    return Ok(Some(Frame::TooLong));
                }
                if self.line.is_empty() {
                    return Ok(None);
                }
                self.returned = true;
                return Ok(Some(Frame::Line(&self.line)));
            }
            let newline = chunk.iter().position(|&b| b == b'\n');
            let body = &chunk[..newline.unwrap_or(chunk.len())];
            if !self.skipping {
                if self.line.len() + body.len() > self.max {
                    self.skipping = true;
                    self.line.clear();
                    self.line.shrink_to(KEPT_CAPACITY);
                } else {
                    self.line.extend_from_slice(body);
                }
            }
            let used = newline.map_or(chunk.len(), |at| at + 1);
            self.inner.consume(used);
            if newline.is_some() {
                if std::mem::take(&mut self.skipping) {
                    return Ok(Some(Frame::TooLong));
                }
                self.returned = true;
                return Ok(Some(Frame::Line(&self.line)));
            }
        }
    }
}
