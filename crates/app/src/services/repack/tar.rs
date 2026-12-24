// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A reader of the pax stream the archive tool writes: only what that
//! tool writes (ustar headers, pax extended headers), with every length
//! held to [`Limits`] before it is read. Nothing in it becomes a path.

use std::io::{self, Read, Write};

use super::{Limits, RepackError};

const BLOCK: usize = 512;

/// Largest pax extended header read. The tool writes one for a long name
/// or a large size, a few hundred bytes at most.
const MAX_PAX: u64 = 64 * 1024;

/// One entry's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    /// Its name, as bytes, never a path.
    pub name: Vec<u8>,
    /// Bytes of data that follow.
    pub size: u64,
    /// Whether it is a regular file; folders, links and the rest are not.
    pub regular: bool,
}

/// The stream, entry by entry.
pub(super) struct Stream<'a> {
    inner: Box<dyn Read + 'a>,
    limits: Limits,
    entries: u64,
    total: u64,
    /// Bytes of the current entry's data not read yet.
    left: u64,
    /// Padding after the current entry's data.
    pad: u64,
    done: bool,
}

impl<'a> Stream<'a> {
    pub fn new(inner: impl Read + 'a, limits: &Limits) -> Self {
        Self {
            inner: Box::new(inner),
            limits: *limits,
            entries: 0,
            total: 0,
            left: 0,
            pad: 0,
            done: false,
        }
    }

    /// The next entry's header, its data not read; `None` at the end.
    /// The previous entry's data is skipped if it was not read.
    pub fn next_entry(&mut self) -> Result<Option<Entry>, RepackError> {
        self.skip_data()?;
        let mut long_name: Option<Vec<u8>> = None;
        let mut long_size: Option<u64> = None;
        loop {
            if self.done {
                return Ok(None);
            }
            let Some(block) = self.block()? else {
                self.done = true;
                return Ok(None);
            };
            if block.iter().all(|&b| b == 0) {
                // The end: a second zero block, or the end of the stream.
                self.done = true;
                return Ok(None);
            }
            check_sum(&block)?;
            self.entries += 1;
            if self.entries > self.limits.max_entries {
                return Err(RepackError::TooManyEntries);
            }
            let size = number(&block[124..136])?;
            let kind = block[156];
            match kind {
                b'x' => {
                    if size > MAX_PAX {
                        return Err(RepackError::NameTooLong);
                    }
                    let data = self.read_exact_vec(size)?;
                    self.skip_bytes(padding(size))?;
                    let (name, size) = pax(&data)?;
                    long_name = name.or(long_name);
                    long_size = size.or(long_size);
                    // The extended header itself is not an entry.
                    self.entries -= 1;
                    continue;
                }
                b'g' => {
                    // Global headers hold nothing we use.
                    if size > MAX_PAX {
                        return Err(RepackError::Malformed);
                    }
                    self.skip_bytes(size.saturating_add(padding(size)))?;
                    self.entries -= 1;
                    continue;
                }
                _ => {}
            }
            let name = match long_name.take() {
                Some(name) => name,
                None => ustar_name(&block),
            };
            if name.len() > self.limits.max_name {
                return Err(RepackError::NameTooLong);
            }
            let size = long_size.take().unwrap_or(size);
            let regular = matches!(kind, b'0' | 0 | b'7');
            // Only regular files carry data in what the tool writes; any
            // other type with data is skipped all the same.
            if size > self.limits.max_entry_size {
                return Err(RepackError::EntryTooLarge);
            }
            self.total = self.total.saturating_add(size);
            if self.total > self.limits.max_total {
                return Err(RepackError::TooLarge);
            }
            self.left = size;
            self.pad = padding(size);
            return Ok(Some(Entry {
                name,
                size,
                regular,
            }));
        }
    }

    /// Reads up to `head.len()` bytes of the current entry's data; how
    /// many.
    pub fn read_head(&mut self, head: &mut [u8]) -> Result<usize, RepackError> {
        let want = usize::try_from(self.left).map_or(head.len(), |left| left.min(head.len()));
        let mut got = 0;
        while got < want {
            match self.inner.read(&mut head[got..want]) {
                Ok(0) => return Err(RepackError::Malformed),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(RepackError::Malformed),
            }
        }
        self.left -= got as u64;
        Ok(got)
    }

    /// Copies the rest of the current entry's data to `out`; how many
    /// bytes.
    pub fn copy_data(&mut self, out: &mut impl Write) -> Result<u64, RepackError> {
        let left = self.left;
        let mut data = (&mut self.inner).take(left);
        let mut buf = vec![0; 64 * 1024];
        let mut copied = 0u64;
        loop {
            let n = match data.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(RepackError::Malformed),
            };
            out.write_all(&buf[..n])
                .map_err(|e| RepackError::Write(e.kind()))?;
            copied += n as u64;
        }
        if copied != left {
            return Err(RepackError::Malformed);
        }
        self.left = 0;
        Ok(copied)
    }

    /// Skips the rest of the current entry's data and its padding.
    pub fn skip_data(&mut self) -> Result<(), RepackError> {
        let skip = self.left.saturating_add(self.pad);
        self.left = 0;
        self.pad = 0;
        self.skip_bytes(skip)
    }

    /// Reads what follows the end, up to `most` bytes, all zero; whether
    /// the stream then ended there.
    pub fn drain(&mut self, most: u64) -> bool {
        let mut buf = vec![0; 8192];
        let mut rest = (&mut self.inner).take(most.saturating_add(1));
        let mut seen = 0u64;
        loop {
            match rest.read(&mut buf) {
                Ok(0) => return seen <= most,
                Ok(n) => {
                    if buf[..n].iter().any(|&b| b != 0) {
                        return false;
                    }
                    seen += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }

    fn skip_bytes(&mut self, n: u64) -> Result<(), RepackError> {
        let skipped = io::copy(&mut (&mut self.inner).take(n), &mut io::sink())
            .map_err(|_| RepackError::Malformed)?;
        if skipped == n {
            Ok(())
        } else {
            Err(RepackError::Malformed)
        }
    }

    fn read_exact_vec(&mut self, n: u64) -> Result<Vec<u8>, RepackError> {
        let mut out = Vec::new();
        (&mut self.inner)
            .take(n)
            .read_to_end(&mut out)
            .map_err(|_| RepackError::Malformed)?;
        if out.len() as u64 == n {
            Ok(out)
        } else {
            Err(RepackError::Malformed)
        }
    }

    /// The next block, or `None` at a clean end of the stream.
    fn block(&mut self) -> Result<Option<[u8; BLOCK]>, RepackError> {
        let mut block = [0; BLOCK];
        let mut got = 0;
        while got < BLOCK {
            match self.inner.read(&mut block[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(RepackError::Malformed),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Err(RepackError::Malformed),
            }
        }
        Ok(Some(block))
    }
}

fn padding(size: u64) -> u64 {
    (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64
}

/// Checks the header's checksum: the sum of its bytes, the checksum
/// field counted as spaces.
fn check_sum(block: &[u8; BLOCK]) -> Result<(), RepackError> {
    let stored = number(&block[148..156])?;
    let sum: u64 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(b)
            }
        })
        .sum();
    if sum == stored {
        Ok(())
    } else {
        Err(RepackError::Malformed)
    }
}

/// A numeric field: octal digits, ended by a space or a zero byte, or
/// base-256 when its first byte has the high bit set.
fn number(field: &[u8]) -> Result<u64, RepackError> {
    if field.first().is_some_and(|b| b & 0x80 != 0) {
        if field[0] != 0x80 {
            // Negative, or larger than any size we accept.
            return Err(RepackError::Malformed);
        }
        let mut n: u64 = 0;
        for &b in &field[1..] {
            n = n
                .checked_mul(256)
                .and_then(|n| n.checked_add(u64::from(b)))
                .ok_or(RepackError::Malformed)?;
        }
        return Ok(n);
    }
    let mut n: u64 = 0;
    let mut digits = false;
    for &b in field {
        match b {
            b'0'..=b'7' => {
                n = n
                    .checked_mul(8)
                    .and_then(|n| n.checked_add(u64::from(b - b'0')))
                    .ok_or(RepackError::Malformed)?;
                digits = true;
            }
            b' ' if !digits => {}
            b' ' | 0 => break,
            _ => return Err(RepackError::Malformed),
        }
    }
    Ok(n)
}

/// The name of a ustar header: its prefix, a slash and its name.
fn ustar_name(block: &[u8; BLOCK]) -> Vec<u8> {
    let field = |range: std::ops::Range<usize>| {
        let raw = &block[range];
        raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())].to_vec()
    };
    let name = field(0..100);
    let prefix = if &block[257..262] == b"ustar" {
        field(345..500)
    } else {
        Vec::new()
    };
    if prefix.is_empty() {
        name
    } else {
        let mut full = prefix;
        full.push(b'/');
        full.extend_from_slice(&name);
        full
    }
}

/// The `path` and `size` records of a pax extended header: each record
/// is `<length> <key>=<value>\n`, its length counting the whole record.
fn pax(data: &[u8]) -> Result<(Option<Vec<u8>>, Option<u64>), RepackError> {
    let (mut name, mut size) = (None, None);
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .ok_or(RepackError::Malformed)?;
        let len: usize = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or(RepackError::Malformed)?;
        if len <= space + 1 || len > rest.len() || rest[len - 1] != b'\n' {
            return Err(RepackError::Malformed);
        }
        let record = &rest[space + 1..len - 1];
        let eq = record
            .iter()
            .position(|&b| b == b'=')
            .ok_or(RepackError::Malformed)?;
        let (key, value) = (&record[..eq], &record[eq + 1..]);
        match key {
            b"path" => name = Some(value.to_vec()),
            b"size" => {
                size = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or(RepackError::Malformed)?,
                );
            }
            _ => {}
        }
        rest = &rest[len..];
    }
    Ok((name, size))
}
