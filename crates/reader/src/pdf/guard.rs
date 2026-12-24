// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks every stream of a PDF before the PDF library reads the file.
//!
//! The library decompresses streams without a limit of its own: a few
//! kilobytes of Flate data can ask for gigabytes, and the cross-reference
//! and object streams are decompressed while the file opens. So every
//! stream the library could read is found first and its filters are run
//! here with a cap, counting what they produce and keeping nothing but
//! what a later filter needs. A file with a stream past
//! [`PdfLimits::max_stream_size`] at any filter, or with filters producing
//! more than [`PdfLimits::max_total_streams`] together, is refused.
//!
//! The streams are found as the library finds them, with its own parser:
//! the library reads a stream only as the value of an object, the
//! dictionary after an `obj` keyword followed by `stream`. So the
//! dictionary after every `obj` in the raw bytes is read with the
//! library's reader, and the stream after it with the library's rules for
//! where its data starts and ends and which filters apply (`/F` before
//! `/Filter`, escaped names, comments). A `stream` keyword after a
//! dictionary that no object explains is refused, as is a stream whose
//! filters are a reference, which cannot be followed before the file is
//! parsed. A stream whose `/Length` is a reference may end at any later
//! `endstream`, so its filters are run up to the last one: they stop on
//! their own where the data ends, and what they read counts against a
//! budget of a few times the file, which bounds the time the check takes.
//!
//! The decoders here follow the library's own (hayro-syntax 0.10): Flate is
//! raw deflate after a valid zlib header is skipped, retried with a zeroed
//! window when it fails; LZW has 4096 entries and early change by default.
//! An encrypted file is refused before this matters ([`is_encrypted`]), so
//! the bytes scanned are the bytes the library decodes.
//!
//! Image filters (DCT, JPX, JBIG2, CCITT) are not run here: their output is
//! bounded by the image's declared size, which is checked per page.

use std::borrow::Cow;

use flate2::{Decompress, FlushDecompress, Status};
use hayro::hayro_syntax::Filter;
use hayro::hayro_syntax::object::{Dict, MaybeRef, Name, Object};
use hayro::hayro_syntax::reader::{Reader, ReaderContext, ReaderExt};
use memchr::memmem;

use crate::ReaderError;
use crate::limits::PdfLimits;

/// The window Flate is retried from: references before the start of the
/// data read zeros, as in the library.
static ZERO_WINDOW: [u8; 32 * 1024] = [0; 32 * 1024];

/// The longest stream dictionary read. One longer is not read here, so
/// the stream after it is refused as one no object explains.
const MAX_DICT: usize = 1024 * 1024;

/// Bytes the check may read for each byte of the file, beyond
/// [`SCAN_SLACK`]: dictionaries are read and stream data decoded about
/// once each in a well-formed file.
const SCAN_FACTOR: u64 = 4;
const SCAN_SLACK: u64 = 16 * 1024 * 1024;

/// A stream an object's dictionary leads to: where that dictionary starts,
/// and where the `stream` keyword after it is.
struct Candidate {
    dict: usize,
    keyword: usize,
}

/// What the check has read so far, against its budget.
struct Budget {
    left: u64,
}

impl Budget {
    fn spend(&mut self, bytes: usize) -> Result<(), ReaderError> {
        self.left = self
            .left
            .checked_sub(bytes as u64)
            .ok_or_else(|| ReaderError::MalformedPdf("the file takes too long to check".into()))?;
        Ok(())
    }
}

/// Refuses a file whose streams decompress past `limits`, that holds a
/// stream no object explains, or whose stream filters are references.
pub(crate) fn check_streams(data: &[u8], limits: &PdfLimits) -> Result<(), ReaderError> {
    let mut budget = Budget {
        left: (data.len() as u64)
            .saturating_mul(SCAN_FACTOR)
            .saturating_add(SCAN_SLACK),
    };
    let mut found = candidates(data, limits, &mut budget)?;
    found.sort_unstable_by_key(|c| c.keyword);
    explained(data, &found)?;
    // A stream's data ends before an `endstream`; without one after it,
    // the library cannot read the stream at all.
    let last_end = memmem::rfind(data, b"endstream");
    let mut total: u64 = 0;
    for candidate in &found {
        if last_end.is_none_or(|end| end < candidate.keyword) {
            continue;
        }
        let produced = check_stream(data, candidate, last_end.unwrap_or(0), limits, &mut budget)?;
        total = total.saturating_add(produced);
        if total > limits.max_total_streams {
            return Err(ReaderError::DecompressionBomb {
                limit: limits.max_total_streams,
            });
        }
    }
    Ok(())
}

/// Every dictionary after an `obj` keyword that a `stream` keyword
/// follows, read with the library's reader. Reading starts after every
/// `obj` in the file, inside strings and stream data too: the library
/// reads an object wherever the cross-reference table points.
fn candidates(
    data: &[u8],
    limits: &PdfLimits,
    budget: &mut Budget,
) -> Result<Vec<Candidate>, ReaderError> {
    let mut found = Vec::new();
    for at in memmem::find_iter(data, b"obj") {
        let after = at + 3;
        let window = &data[..data.len().min(after.saturating_add(MAX_DICT))];
        let mut r = Reader::new(window);
        r.jump(after);
        r.skip_white_spaces_and_comments();
        let dict = r.offset();
        if r.peek_tag(b"<<").is_none() {
            continue;
        }
        if r.read_without_context::<Dict<'_>>().is_none() {
            // The reader gives no position after a failure: count it all.
            budget.spend(window.len() - dict)?;
            continue;
        }
        r.skip_white_spaces_and_comments();
        budget.spend(r.offset() - at)?;
        if r.peek_tag(b"stream").is_some() {
            found.push(Candidate {
                dict,
                keyword: r.offset(),
            });
            if found.len() > limits.max_streams {
                return Err(ReaderError::MalformedPdf(format!(
                    "more than {} streams",
                    limits.max_streams
                )));
            }
        }
    }
    Ok(found)
}

/// Refuses a `stream` keyword that follows what may be a dictionary (a
/// `>>`, or a comment line) when no candidate explains it: the library's
/// repair could still read it, unchecked. `found` is sorted by keyword.
fn explained(data: &[u8], found: &[Candidate]) -> Result<(), ReaderError> {
    for at in memmem::find_iter(data, b"stream") {
        if data[..at].ends_with(b"end") || !opens_data(data, at) {
            continue;
        }
        if found.binary_search_by_key(&at, |c| c.keyword).is_ok() {
            continue;
        }
        if after_dictionary(data, at) {
            return Err(ReaderError::MalformedPdf(
                "a stream outside an object".into(),
            ));
        }
    }
    Ok(())
}

/// Whether the `stream` keyword at `at` is followed as the library needs
/// it to start data: spaces or tabs, then an end of line.
fn opens_data(data: &[u8], at: usize) -> bool {
    data[at + 6..]
        .iter()
        .find(|&&b| b != b' ' && b != b'\t')
        .is_some_and(|&b| b == b'\n' || b == b'\r')
}

/// How far back a comment line before a `stream` keyword is looked for;
/// a line longer than this counts as one.
const LINE_SEARCH: usize = 64 * 1024;

/// Whether the bytes before `at` may end a dictionary followed by white
/// space and comments: the last other bytes are `>>`, or their line holds
/// a `%` (or is too long to look through).
fn after_dictionary(data: &[u8], at: usize) -> bool {
    let before = &data[..at];
    let Some(last) = before.iter().rposition(|&b| !is_white(b)) else {
        return false;
    };
    if before[..=last].ends_with(b">>") {
        return true;
    }
    let from = (last + 1).saturating_sub(LINE_SEARCH);
    match before[from..=last]
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')
    {
        Some(eol) => before[from + eol + 1..=last].contains(&b'%'),
        None => from > 0 || before[..=last].contains(&b'%'),
    }
}

/// Decodes the stream of `candidate` as the library would, returning the
/// bytes its filters produce. `last_end` is the last `endstream` in the
/// file.
fn check_stream(
    data: &[u8],
    candidate: &Candidate,
    last_end: usize,
    limits: &PdfLimits,
    budget: &mut Budget,
) -> Result<u64, ReaderError> {
    let mut r = Reader::new(data);
    r.jump(candidate.dict);
    let Some(Object::Stream(stream)) = r.read_indirect::<Object<'_>>(&ReaderContext::dummy())
    else {
        return Ok(0);
    };
    let dict = stream.dict();
    if filters_by_reference(dict) {
        return Err(ReaderError::MalformedPdf(
            "a stream names its filters by reference".into(),
        ));
    }
    let raw = stream.raw_data();
    // Finding the end of the data reads it once.
    budget.spend(raw.len())?;
    // The data is a slice of `data`, so its start is an offset in it.
    let start = (raw.as_ptr() as usize).wrapping_sub(data.as_ptr() as usize);
    let input = if matches!(
        dict.get_raw::<Object<'_>>(b"Length"),
        Some(MaybeRef::Ref(_))
    ) {
        // The library follows the reference; the data may run to any
        // later `endstream`.
        data.get(start..last_end.max(start)).unwrap_or(&raw)
    } else {
        &raw
    };
    let filters = stream.filters();
    let cap = limits.max_stream_size;
    let decoded = decode(input, &filters, cap)?;
    budget.spend(decoded.consumed)?;
    let mut produced = decoded.produced;
    // Data the dictionary does not call Flate is inflated too, in case
    // the dictionary is read differently somewhere: the usual bomb.
    if filters.first() != Some(&Filter::FlateDecode) {
        let flate = decode(input, &[Filter::FlateDecode], cap)?;
        budget.spend(flate.consumed)?;
        produced = produced.saturating_add(flate.produced);
    }
    Ok(produced)
}

/// Whether the dictionary's filters, under `/F` or `/Filter`, are a
/// reference or an array holding one.
fn filters_by_reference(dict: &Dict<'_>) -> bool {
    [b"F".as_slice(), b"Filter"]
        .iter()
        .any(|key| match dict.get_raw::<Object<'_>>(key) {
            Some(MaybeRef::Ref(_)) => true,
            Some(MaybeRef::NotRef(Object::Array(array))) => array
                .raw_iter()
                .any(|item| matches!(item, MaybeRef::Ref(_))),
            _ => false,
        })
}

/// Whether the file declares encryption: an `/Encrypt` key, which only a
/// trailer or a cross-reference stream holds, spelled plainly or with
/// `#` escapes, as the library reads names. The library opens files
/// encrypted with an empty user password without asking, and their
/// streams cannot be checked from the raw bytes, so every encrypted file
/// is refused as protected.
pub(crate) fn is_encrypted(data: &[u8]) -> bool {
    memchr::memchr_iter(b'/', data).any(|slash| {
        let body = &data[slash + 1..];
        let len = body
            .iter()
            .position(|&b| is_delimiter(b))
            .unwrap_or(body.len());
        let name = &body[..len];
        // `Encrypt` is 7 bytes; each escape spells one in 3.
        (7..=21).contains(&len)
            && (name == b"Encrypt"
                || (name.contains(&b'#') && Name::new(name).is_some_and(|n| &*n == b"Encrypt")))
    })
}

/// What `data` decodes to through `filters`, in bytes, refusing more than
/// `cap` at any step. Stops at the first image filter.
pub(crate) fn decoded_len(data: &[u8], filters: &[Filter], cap: u64) -> Result<u64, ReaderError> {
    decode(data, filters, cap).map(|d| d.len)
}

/// What decoding a stream took and gave.
struct Decoded {
    /// The size of the result.
    len: u64,
    /// Bytes every filter produced, added up.
    produced: u64,
    /// Bytes of the input the first filter read.
    consumed: usize,
}

fn decode(data: &[u8], filters: &[Filter], cap: u64) -> Result<Decoded, ReaderError> {
    let mut current: Cow<'_, [u8]> = Cow::Borrowed(data);
    let mut produced: u64 = 0;
    let mut consumed = None;
    for (i, filter) in filters.iter().enumerate() {
        // Only the last expanding filter can count without keeping.
        let keep = filters[i + 1..].iter().any(|f| !is_image_filter(*f));
        let step = match filter {
            Filter::AsciiHexDecode => ascii_hex(&current),
            Filter::Ascii85Decode => ascii_85(&current, cap)?,
            Filter::FlateDecode => flate(&current, cap, keep)?,
            Filter::LzwDecode => lzw(&current, cap, keep)?,
            Filter::RunLengthDecode => run_length(&current, cap, keep)?,
            Filter::Crypt => continue,
            Filter::CcittFaxDecode
            | Filter::Jbig2Decode
            | Filter::DctDecode
            | Filter::JpxDecode => break,
        };
        consumed.get_or_insert(step.consumed);
        produced = produced.saturating_add(step.out.len());
        match step.out {
            Output::Kept(bytes) => current = Cow::Owned(bytes),
            Output::Counted(len) => {
                return Ok(Decoded {
                    len,
                    produced,
                    consumed: consumed.unwrap_or(0),
                });
            }
        }
    }
    Ok(Decoded {
        len: current.len() as u64,
        produced,
        consumed: consumed.unwrap_or(0),
    })
}

fn is_image_filter(filter: Filter) -> bool {
    matches!(
        filter,
        Filter::CcittFaxDecode | Filter::Jbig2Decode | Filter::DctDecode | Filter::JpxDecode
    )
}

enum Output {
    Kept(Vec<u8>),
    Counted(u64),
}

impl Output {
    fn len(&self) -> u64 {
        match self {
            Self::Kept(bytes) => bytes.len() as u64,
            Self::Counted(len) => *len,
        }
    }

    fn of(keep: bool, kept: Vec<u8>, produced: u64) -> Self {
        if keep {
            Self::Kept(kept)
        } else {
            Self::Counted(produced)
        }
    }
}

/// One filter's work: what it gave, and how much of its input it read.
struct Step {
    out: Output,
    consumed: usize,
}

fn bomb(cap: u64) -> ReaderError {
    ReaderError::DecompressionBomb { limit: cap }
}

/// PDF white-space characters (ISO 32000-1, 7.2.2).
fn is_white(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\0')
}

/// White space and the PDF delimiters, which end a name.
fn is_delimiter(b: u8) -> bool {
    is_white(b)
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// Flate as the library reads it: raw deflate after a valid zlib header,
/// and once more from a zeroed window if the first pass fails. When both
/// fail, the library keeps what the second pass gave.
fn flate(data: &[u8], cap: u64, keep: bool) -> Result<Step, ReaderError> {
    let (header, body) = match data {
        [cmf, flg, body @ ..]
            if cmf & 0x0f == 0x08
                && (u16::from(*cmf) << 8 | u16::from(*flg)).is_multiple_of(31)
                && flg & 0x20 == 0 =>
        {
            (2, body)
        }
        _ => (0, data),
    };
    let (first, read) = inflate(body, cap, keep, false)?;
    let (out, read) = if let Ok(out) = first {
        (out, read)
    } else {
        let (retry, again) = inflate(body, cap, keep, true)?;
        (retry.unwrap_or_else(|partial| partial), read.max(again))
    };
    Ok(Step {
        out,
        consumed: header + read,
    })
}

/// One inflate pass, and how much of `data` it read. `Err(..)` inside is
/// a corrupt stream, with what it gave before failing.
fn inflate(
    data: &[u8],
    cap: u64,
    keep: bool,
    zero_window: bool,
) -> Result<(Result<Output, Output>, usize), ReaderError> {
    let mut inflater = Decompress::new(false);
    if zero_window && inflater.set_dictionary(&ZERO_WINDOW).is_err() {
        return Ok((Err(Output::Counted(0)), 0));
    }
    let mut rest = data;
    let mut buffer = vec![0u8; 16 * 1024];
    let mut kept = Vec::new();
    let mut produced: u64 = 0;
    loop {
        let (before_in, before_out) = (inflater.total_in(), inflater.total_out());
        let result = inflater.decompress(rest, &mut buffer, FlushDecompress::Finish);
        let consumed = usize::try_from(inflater.total_in() - before_in).unwrap_or(rest.len());
        let made = usize::try_from(inflater.total_out() - before_out).unwrap_or(0);
        rest = rest.get(consumed..).unwrap_or_default();
        produced += made as u64;
        if produced > cap {
            return Err(bomb(cap));
        }
        if keep {
            kept.extend_from_slice(&buffer[..made]);
        }
        let read = data.len() - rest.len();
        match result {
            Ok(Status::Ok | Status::BufError) if consumed != 0 || made != 0 => {}
            Ok(_) => return Ok((Ok(Output::of(keep, kept, produced)), read)),
            Err(_) => return Ok((Err(Output::of(keep, kept, produced)), read)),
        }
    }
}

/// LZW as the library reads it: 4096 entries, codes of 9 to 12 bits, and
/// early change unless the parameters say otherwise. Both settings are
/// tried, as the parameters are not read here, and the larger result
/// counts.
fn lzw(data: &[u8], cap: u64, keep: bool) -> Result<Step, ReaderError> {
    let early = lzw_pass(data, cap, keep, true)?;
    let late = lzw_pass(data, cap, keep, false)?;
    let consumed = early.consumed.max(late.consumed);
    let out = if late.out.len() > early.out.len() {
        late.out
    } else {
        early.out
    };
    Ok(Step { out, consumed })
}

fn lzw_pass(data: &[u8], cap: u64, keep: bool, early_change: bool) -> Result<Step, ReaderError> {
    const CLEAR: usize = 256;
    const EOD: usize = 257;
    const MAX_ENTRIES: usize = 4096;
    const INITIAL: usize = 258;

    // Entries 256 and 257 are the clear and end codes, never looked up.
    let mut table: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
    table.push(Vec::new());
    table.push(Vec::new());
    let mut out = Vec::new();
    let mut produced: u64 = 0;
    let mut prev: Option<usize> = None;
    let mut bits = BitReader::new(data);
    let width = |len: usize| {
        let adjusted = len + usize::from(early_change);
        match adjusted {
            2048.. => 12,
            1024.. => 11,
            512.. => 10,
            _ => 9,
        }
    };
    let mut emit = |entry: &[u8], produced: &mut u64| -> Result<(), ReaderError> {
        *produced += entry.len() as u64;
        if *produced > cap {
            return Err(bomb(cap));
        }
        if keep {
            out.extend_from_slice(entry);
        }
        Ok(())
    };
    while let Some(code) = bits.read(width(table.len())) {
        match code {
            CLEAR => {
                table.truncate(INITIAL);
                prev = None;
            }
            EOD => break,
            code if code < table.len() && code != CLEAR && code != EOD => {
                let first = table[code][0];
                emit(&table[code], &mut produced)?;
                if let Some(p) = prev
                    && table.len() < MAX_ENTRIES
                    && let Some(base) = table.get(p).filter(|e| !e.is_empty())
                {
                    let mut entry = base.clone();
                    entry.push(first);
                    table.push(entry);
                }
                prev = Some(code);
            }
            code if code == table.len() => {
                let Some(base) = prev.and_then(|p| table.get(p)).filter(|e| !e.is_empty()) else {
                    break;
                };
                if table.len() >= MAX_ENTRIES {
                    break;
                }
                let mut entry = base.clone();
                entry.push(base[0]);
                emit(&entry, &mut produced)?;
                table.push(entry);
                prev = Some(code);
            }
            _ => break,
        }
    }
    Ok(Step {
        out: Output::of(keep, out, produced),
        consumed: bits.bit.div_ceil(8),
    })
}

/// Most-significant-bit-first codes, as LZW in PDF is packed.
struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn read(&mut self, width: u8) -> Option<usize> {
        let mut value = 0usize;
        for _ in 0..width {
            let byte = *self.data.get(self.bit / 8)?;
            let set = (byte >> (7 - self.bit % 8)) & 1;
            value = (value << 1) | usize::from(set);
            self.bit += 1;
        }
        Some(value)
    }
}

/// Run-length decoding (ISO 32000-1, 7.4.5), ending at the end code or at
/// a run cut short, as the library does.
fn run_length(data: &[u8], cap: u64, keep: bool) -> Result<Step, ReaderError> {
    let mut out = Vec::new();
    let mut produced: u64 = 0;
    let mut i = 0;
    while let Some(&length) = data.get(i) {
        i += 1;
        let added = match length {
            128 => break,
            0..=127 => {
                let n = usize::from(length) + 1;
                let Some(bytes) = data.get(i..i + n) else {
                    break;
                };
                if keep {
                    out.extend_from_slice(bytes);
                }
                i += n;
                n
            }
            _ => {
                let n = 257 - usize::from(length);
                let Some(&byte) = data.get(i) else { break };
                i += 1;
                if keep {
                    out.resize(out.len() + n, byte);
                }
                n
            }
        };
        produced += added as u64;
        if produced > cap {
            return Err(bomb(cap));
        }
    }
    Ok(Step {
        out: Output::of(keep, out, produced),
        consumed: i,
    })
}

/// `ASCIIHex` decoding: never longer than its input.
fn ascii_hex(data: &[u8]) -> Step {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    let mut consumed = data.len();
    for (i, &b) in data.iter().enumerate() {
        if b == b'>' {
            consumed = i + 1;
            break;
        }
        let Some(v) = (b as char).to_digit(16) else {
            continue;
        };
        // A hex digit is below 16.
        #[allow(clippy::cast_possible_truncation)]
        let v = v as u8;
        match high.take() {
            Some(h) => out.push(h << 4 | v),
            None => high = Some(v),
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Step {
        out: Output::Kept(out),
        consumed,
    }
}

/// ASCII85 decoding: `z` stands for four zero bytes, so the output can be
/// four times the input, and is capped.
fn ascii_85(data: &[u8], cap: u64) -> Result<Step, ReaderError> {
    let mut out = Vec::new();
    let mut group = [0u8; 5];
    let mut n = 0;
    let mut consumed = data.len();
    let push = |out: &mut Vec<u8>, bytes: &[u8]| -> Result<(), ReaderError> {
        out.extend_from_slice(bytes);
        if out.len() as u64 > cap {
            Err(bomb(cap))
        } else {
            Ok(())
        }
    };
    for (i, &b) in data.iter().enumerate() {
        match b {
            b'~' => {
                consumed = i + 1;
                break;
            }
            b'z' if n == 0 => push(&mut out, &[0; 4])?,
            b'!'..=b'u' => {
                group[n] = b - b'!';
                n += 1;
                if n == 5 {
                    push(&mut out, &base85(group).to_be_bytes())?;
                    n = 0;
                }
            }
            _ => {}
        }
    }
    if n > 1 {
        group[n..].fill(84);
        push(&mut out, &base85(group).to_be_bytes()[..n - 1])?;
    }
    Ok(Step {
        out: Output::Kept(out),
        consumed,
    })
}

fn base85(group: [u8; 5]) -> u32 {
    group.iter().fold(0u32, |acc, &d| {
        acc.wrapping_mul(85).wrapping_add(u32::from(d))
    })
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::io::Write as _;

    use super::*;

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn kept(step: Step) -> Vec<u8> {
        match step.out {
            Output::Kept(bytes) => bytes,
            Output::Counted(_) => panic!("not kept"),
        }
    }

    fn small() -> PdfLimits {
        PdfLimits {
            max_stream_size: 1 << 20,
            max_total_streams: 3 << 20,
            ..PdfLimits::default()
        }
    }

    fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut out =
            format!("1 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out
    }

    #[test]
    fn a_flate_bomb_is_refused_and_a_small_stream_passes() {
        let bomb = stream("/Filter /FlateDecode", &zlib(&vec![0; 2 << 20]));
        assert!(matches!(
            check_streams(&bomb, &small()),
            Err(ReaderError::DecompressionBomb { .. })
        ));
        let fine = stream("/Filter /FlateDecode", &zlib(&vec![0; 1000]));
        assert!(check_streams(&fine, &small()).is_ok());
    }

    #[test]
    fn streams_are_counted_together() {
        let one = stream("/Filter [/FlateDecode]", &zlib(&vec![7; 900 << 10]));
        let many = one.repeat(4);
        assert!(check_streams(&one, &small()).is_ok());
        assert!(matches!(
            check_streams(&many, &small()),
            Err(ReaderError::DecompressionBomb { .. })
        ));
    }

    #[test]
    fn a_bomb_behind_an_ascii_filter_or_a_reference_is_found() {
        let hex: String = zlib(&vec![0; 2 << 20])
            .iter()
            .fold(String::new(), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            });
        let wrapped = stream("/Filter [/AHx /Fl]", hex.as_bytes());
        assert!(check_streams(&wrapped, &small()).is_err());
        let referenced = stream("/Filter 5 0 R", &zlib(&vec![0; 2 << 20]));
        assert!(check_streams(&referenced, &small()).is_err());
    }

    #[test]
    fn run_length_and_lzw_are_capped() {
        // 128 bytes per two input bytes.
        let runs: Vec<u8> = [129u8, 0].repeat(10_000);
        let bomb = stream("/Filter /RunLengthDecode", &runs);
        assert!(check_streams(&bomb, &small()).is_err());
        assert_eq!(
            decoded_len(
                &[4, 10, 11, 12, 13, 14, 253, 3, 128],
                &[Filter::RunLengthDecode],
                100
            )
            .unwrap(),
            9
        );
        // The LZW example of ISO 32000-1, 7.4.4.2: 45 45 45 45 45 65 45 45 45 66.
        let lzw = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(decoded_len(&lzw, &[Filter::LzwDecode], 100).unwrap(), 10);
        assert!(decoded_len(&lzw, &[Filter::LzwDecode], 5).is_err());
    }

    #[test]
    fn ascii_decoders_match_the_standard() {
        assert_eq!(kept(ascii_hex(b"48 65 6c6C6f7>")), b"Hellop");
        assert_eq!(kept(ascii_85(b"87cURDZ~>", 100).unwrap()), b"Hello");
        assert_eq!(kept(ascii_85(b"z~>", 100).unwrap()), [0; 4]);
    }

    #[test]
    fn flate_data_counts_whatever_the_dictionary_says() {
        let unnamed = stream("/Filter /Unknown", &zlib(&vec![0; 2 << 20]));
        assert!(check_streams(&unnamed, &small()).is_err());
        let hidden = stream("/Filter (FlateDecode)", &zlib(&vec![0; 2 << 20]));
        assert!(check_streams(&hidden, &small()).is_err());
    }

    #[test]
    fn many_streams_without_an_end_are_checked_in_linear_time() {
        let quick = |data: &[u8]| {
            let started = std::time::Instant::now();
            let checked = check_streams(data, &PdfLimits::default());
            assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
            checked
        };
        // Outside objects, no stream is read: each is refused at once.
        let mut bare = b">>stream\n".repeat(200_000);
        bare.extend(std::iter::repeat_n(b'x', 1 << 20));
        assert!(matches!(quick(&bare), Err(ReaderError::MalformedPdf(_))));
        // Streams with nothing to end them, after one that ends: the
        // library cannot read them, and they are not searched for an end.
        let mut open = stream("", b"done");
        open.extend(b"1 0 obj << /Length 5 >>stream\n".repeat(200_000));
        open.extend(std::iter::repeat_n(b'x', 1 << 20));
        assert!(quick(&open).is_ok());
        // Streams whose lengths are references and whose data all runs
        // to one distant end: each is read to it, and the budget ends the
        // check long before that adds up.
        let mut far = b"1 0 obj << /Length 5 0 R >>stream\n".repeat(200_000);
        far.extend(std::iter::repeat_n(b'x', 1 << 20));
        far.extend_from_slice(b"\nendstream");
        assert!(matches!(quick(&far), Err(ReaderError::MalformedPdf(_))));
    }

    /// A Flate bomb `data` inflates to past [`small`]'s stream cap, written
    /// in hex for chains that start with `/AHx`.
    fn bomb_data() -> (Vec<u8>, Vec<u8>) {
        let flate = zlib(&vec![0; 2 << 20]);
        let hex = flate.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        (flate, hex.into_bytes())
    }

    fn object(dict: &str, between: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = format!("1 0 obj\n<< {dict} /Length {} >>", data.len()).into_bytes();
        out.extend_from_slice(between);
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out
    }

    fn refused(data: &[u8]) -> bool {
        check_streams(data, &small()).is_err()
    }

    #[test]
    fn a_stream_is_found_where_the_library_finds_it() {
        let (flate, _) = bomb_data();
        // Blanks after the keyword, before its end of line.
        assert!(refused(&object(
            "/Filter /FlateDecode",
            b"\nstream  \n",
            &flate
        )));
        assert!(refused(&object(
            "/Filter /FlateDecode",
            b"\nstream\t\r\n",
            &flate
        )));
        // A comment between the dictionary and the keyword.
        assert!(refused(&object(
            "/Filter /FlateDecode",
            b" % note\nstream\n",
            &flate
        )));
    }

    #[test]
    fn filters_are_read_as_the_library_reads_them() {
        let (_, hex) = bomb_data();
        let between = b"\nstream\n";
        // `/F` names the filters too, and comes first.
        assert!(refused(&object("/F [/AHx /Fl]", between, &hex)));
        // Escaped names.
        assert!(refused(&object("/Fil#74er [/AHx /Fl]", between, &hex)));
        assert!(refused(&object(
            "/Filter [/AHx /Fl#61teDecode]",
            between,
            &hex
        )));
        // A `/Filter` in a nested dictionary or a string before the real one.
        assert!(refused(&object(
            "/DecodeParms << /Filter /Fl >> /Filter [/AHx /Fl]",
            between,
            &hex
        )));
        assert!(refused(&object(
            "/S (/Filter /Fl) /Filter [/AHx /Fl]",
            between,
            &hex
        )));
        // Brackets inside a string after the filters.
        assert!(refused(&object(
            "/Filter [/AHx /Fl] /X (<<)",
            between,
            &hex
        )));
        // A comment inside the filter list.
        assert!(refused(&object(
            "/Filter [/AHx % hex\n /Fl]",
            between,
            &hex
        )));
        // Filters behind a reference cannot be checked.
        assert!(refused(&object("/Filter 5 0 R", between, b"plain")));
        assert!(refused(&object("/Filter [/AHx 5 0 R]", between, b"plain")));
        // A well-formed stream with the same filters and a small result passes.
        let small_hex = zlib(&[0; 100]).iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        assert!(!refused(&object(
            "/Filter [/AHx /Fl]",
            between,
            small_hex.as_bytes()
        )));
    }

    #[test]
    fn data_runs_to_the_length_past_a_word_endstream_inside_it() {
        // A stored block holding the word, then the bomb, in one deflate
        // stream: the library takes `/Length` bytes, not the first word.
        let word = b"\nendstream\n";
        let mut data = vec![0x78, 0x01, 0x00];
        let len = u16::try_from(word.len()).unwrap();
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(word);
        let mut raw = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        raw.write_all(&vec![0; 2 << 20]).unwrap();
        data.extend_from_slice(&raw.finish().unwrap());
        assert!(refused(&object(
            "/Filter /FlateDecode",
            b"\nstream\n",
            &data
        )));
        // With the length a reference, the data may run to any later end.
        let mut by_reference =
            b"1 0 obj\n<< /Filter /FlateDecode /Length 2 0 R >>\nstream\n".to_vec();
        by_reference.extend_from_slice(&data);
        by_reference.extend_from_slice(b"\nendstream\nendobj\n2 0 obj\n9\nendobj\n");
        assert!(refused(&by_reference));
    }

    #[test]
    fn a_stream_outside_an_object_is_refused() {
        let (flate, _) = bomb_data();
        // The library's repair reads object streams at any dictionary.
        let mut data = b"<< /Type /ObjStm /N 1 /First 4 /Filter /FlateDecode >>\nstream\n".to_vec();
        data.extend_from_slice(&zlib(b"1 0 << >>"));
        data.extend_from_slice(b"\nendstream\n");
        assert!(matches!(
            check_streams(&data, &small()),
            Err(ReaderError::MalformedPdf(_))
        ));
        // Nor does a comment hide one, whatever explains it.
        let mut commented = b"junk << /Filter /FlateDecode >> % then\nstream\n".to_vec();
        commented.extend_from_slice(&flate);
        commented.extend_from_slice(b"\nendstream\n");
        assert!(refused(&commented));
    }

    #[test]
    fn every_filter_counts_towards_the_total() {
        // A stream inflating to deflate data that inflates to nothing:
        // empty stored blocks. The first step is the work.
        let empty_blocks = [0x00u8, 0x00, 0x00, 0xff, 0xff].repeat(200_000);
        let twice = zlib(&empty_blocks);
        let one = object("/Filter [/FlateDecode /FlateDecode]", b"\nstream\n", &twice);
        let limits = PdfLimits {
            max_total_streams: 3 << 20,
            ..PdfLimits::default()
        };
        assert!(check_streams(&one, &limits).is_ok());
        assert!(matches!(
            check_streams(&one.repeat(4), &limits),
            Err(ReaderError::DecompressionBomb { .. })
        ));
    }

    #[test]
    fn a_flate_stream_that_fails_twice_counts_the_second_pass() {
        // A fixed-Huffman block copying 3 bytes from 1 back, which fails
        // the first pass at once, and an empty stored block to end on a
        // byte; then 2 MiB in blocks that are not final, and a block of
        // the reserved type, so the second pass fails too, after them.
        let mut data = vec![0x02, 0x02, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff];
        let mut deflate = flate2::Compress::new(flate2::Compression::best(), false);
        let mut body = Vec::with_capacity(64 << 10);
        deflate
            .compress_vec(&vec![0; 2 << 20], &mut body, flate2::FlushCompress::Sync)
            .unwrap();
        data.extend_from_slice(&body);
        data.push(0x07);
        let one = object("/Filter /FlateDecode", b"\nstream\n", &data);
        let limits = PdfLimits {
            max_stream_size: 4 << 20,
            max_total_streams: 3 << 20,
            ..PdfLimits::default()
        };
        assert!(check_streams(&one, &limits).is_ok());
        assert!(matches!(
            check_streams(&one.repeat(2), &limits),
            Err(ReaderError::DecompressionBomb { .. })
        ));
    }

    #[test]
    fn endstream_and_words_in_data_are_not_streams() {
        let mut data = b"%PDF-1.7\r".to_vec();
        data.extend_from_slice(&stream("", b"a stream of words"));
        data.extend_from_slice(b"stream without a dictionary\n");
        data.extend_from_slice(b"word\nstream\n");
        // Neither is a keyword the library would start data after.
        data.extend_from_slice(b"<< >>streamline\n<< >>stream x\n");
        assert!(check_streams(&data, &small()).is_ok());
        // A comment on the line before may hide the end of a dictionary.
        data.extend_from_slice(b"<< >> %\r\nstream\r\n");
        assert!(check_streams(&data, &small()).is_err());
    }

    #[test]
    fn a_long_line_before_a_stream_keyword_is_looked_through_once() {
        // Words without an end of line: looking for a comment on each
        // one's line must not go back to the start of the file each time.
        let mut data = vec![b'x'; LINE_SEARCH + 1];
        data.extend_from_slice(b" stream\n");
        assert!(check_streams(&data, &small()).is_err());
        let line = b"words stream \r".repeat(100_000);
        let started = std::time::Instant::now();
        assert!(check_streams(&line, &small()).is_ok());
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    #[test]
    fn the_number_of_streams_is_limited() {
        let one = stream("", b"data");
        let limits = PdfLimits {
            max_streams: 2,
            ..small()
        };
        assert!(check_streams(&one.repeat(2), &limits).is_ok());
        assert!(matches!(
            check_streams(&one.repeat(3), &limits),
            Err(ReaderError::MalformedPdf(_))
        ));
    }

    #[test]
    fn encryption_is_found_by_its_key_only() {
        assert!(is_encrypted(b"trailer << /Root 1 0 R /Encrypt 5 0 R >>"));
        assert!(is_encrypted(b"<</Encrypt<</V 4>>>>"));
        assert!(!is_encrypted(b"<< /EncryptMetadata false >>"));
        // The library reads names with `#` escapes.
        assert!(is_encrypted(b"trailer << /Root 1 0 R /Encr#79pt 5 0 R >>"));
        assert!(is_encrypted(b"<</#45#6e#63#72#79#70#74<</V 4>>>>"));
        assert!(!is_encrypted(b"<< /Encr#79ptMetadata false >>"));
        assert!(!is_encrypted(b"trailer << /Root 1 0 R >>"));
    }

    fn deflate(bytes: &[u8]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// LZW as ISO 32000-1, 7.4.4.2 describes it, with or without early
    /// change: what a writer of such streams does.
    // Bytes are taken from the low bits of the accumulator on purpose.
    #[allow(clippy::cast_possible_truncation)]
    fn lzw_encode(bytes: &[u8], early_change: bool) -> Vec<u8> {
        let mut table: std::collections::HashMap<Vec<u8>, usize> =
            (0..=255u8).map(|b| (vec![b], usize::from(b))).collect();
        let mut next = 258;
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u64, 0u32);
        // The reader's table lags one entry behind, except right after a
        // clear: it adds an entry only on the code after.
        let mut put = |code: usize, size: usize, out: &mut Vec<u8>| {
            let width = match size + usize::from(early_change) {
                2048.. => 12,
                1024.. => 11,
                512.. => 10,
                _ => 9,
            };
            acc = acc << width | code as u64;
            bits += width;
            while bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        };
        put(256, next, &mut out);
        let mut fresh = true;
        let size = |next: usize, fresh: bool| if fresh { next } else { next - 1 };
        let mut word: Vec<u8> = Vec::new();
        for &b in bytes {
            let mut longer = word.clone();
            longer.push(b);
            if table.contains_key(&longer) {
                word = longer;
                continue;
            }
            put(table[&word], size(next, fresh), &mut out);
            fresh = false;
            if next < 4094 {
                table.insert(longer, next);
                next += 1;
            } else {
                put(256, size(next, fresh), &mut out);
                table.retain(|k, _| k.len() == 1);
                next = 258;
                fresh = true;
            }
            word = vec![b];
        }
        if !word.is_empty() {
            put(table[&word], size(next, fresh), &mut out);
            fresh = false;
            next += 1;
        }
        put(257, size(next, fresh), &mut out);
        if bits > 0 {
            out.push((acc << (8 - bits)) as u8);
        }
        out
    }

    #[test]
    fn decoders_give_exact_sizes_and_stop_at_the_cap() {
        let zeros = vec![0u8; 3 << 20];
        let exact = |data: &[u8], filters: &[Filter]| decode(data, filters, u64::MAX).unwrap();
        // Flate with and without a zlib header, at a high ratio.
        assert_eq!(exact(&zlib(&zeros), &[Filter::FlateDecode]).len, 3 << 20);
        assert_eq!(exact(&deflate(&zeros), &[Filter::FlateDecode]).len, 3 << 20);
        // Flate twice: the first result is inflated again, and both count.
        let twice = zlib(&zlib(&zeros));
        let both = exact(&twice, &[Filter::FlateDecode, Filter::FlateDecode]);
        assert_eq!(both.len, 3 << 20);
        assert_eq!(both.produced, zlib(&zeros).len() as u64 + (3 << 20));
        // The raw inflate stops before the zlib checksum.
        assert_eq!(both.consumed, twice.len() - 4);
        // Image filters after it stop decoding; before nothing is decoded.
        let image = exact(&zlib(&zeros), &[Filter::FlateDecode, Filter::DctDecode]);
        assert_eq!(image.len, 3 << 20);
        assert_eq!(exact(b"jpeg", &[Filter::DctDecode]).produced, 0);
        // The cap is the most allowed, at every decoder.
        let at = |data: &[u8], filters: &[Filter], cap| decode(data, filters, cap).is_ok();
        assert!(at(&zlib(&zeros), &[Filter::FlateDecode], 3 << 20));
        assert!(!at(&zlib(&zeros), &[Filter::FlateDecode], (3 << 20) - 1));
        let runs = [129u8, 7].repeat(10);
        assert!(at(&runs, &[Filter::RunLengthDecode], 1280));
        assert!(!at(&runs, &[Filter::RunLengthDecode], 1279));
        assert!(at(b"zz~>", &[Filter::Ascii85Decode], 8));
        assert!(!at(b"zz~>", &[Filter::Ascii85Decode], 7));
        let text: Vec<u8> = (0..20_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let packed = lzw_encode(&text, true);
        assert!(at(&packed, &[Filter::LzwDecode], 20_000));
        assert!(!at(&packed, &[Filter::LzwDecode], 19_999));
    }

    #[test]
    // Test data is the low byte of a hash on purpose.
    #[allow(clippy::cast_possible_truncation)]
    fn lzw_reads_every_code_width_and_both_early_change_settings() {
        // Varied data fills the table past 512, 1024 and 2048 entries and
        // clears it, so every width is read.
        let text: Vec<u8> = (0..60_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for early in [true, false] {
            let packed = lzw_encode(&text, early);
            let step = lzw(&packed, u64::MAX, true).unwrap();
            assert!(
                matches!(&step.out, Output::Kept(b) if *b == text),
                "early {early}"
            );
            assert_eq!(step.consumed, packed.len());
            // Data after the end code is not read.
            let mut longer = packed.clone();
            longer.extend_from_slice(&[0xff; 64]);
            assert_eq!(lzw(&longer, u64::MAX, false).unwrap().out.len(), 60_000);
        }
    }

    #[test]
    fn run_length_and_ascii_decoders_stop_at_their_ends() {
        let rl = run_length(&[1, b'a', b'b', 128, 0, b'c'], u64::MAX, true).unwrap();
        assert!(matches!(&rl.out, Output::Kept(b) if b == b"ab"));
        assert_eq!(rl.consumed, 4);
        let hex = ascii_hex(b"41 42>4344");
        assert_eq!(kept(hex), b"AB");
        assert_eq!(ascii_hex(b"4142>43").consumed, 5);
        assert_eq!(ascii_hex(b"4142").consumed, 4);
        // `z` only stands for zeros between groups.
        assert_eq!(kept(ascii_85(b"!!!!!z~>", 100).unwrap()), [0; 8]);
        assert_eq!(kept(ascii_85(b"!!z~>", 100).unwrap()), [0; 1]);
        assert_eq!(ascii_85(b"87cURD]~>x", 100).unwrap().consumed, 8);
        // A final group of one character gives nothing.
        assert_eq!(kept(ascii_85(b"87cURD~>", 100).unwrap()), b"Hell");
        assert_eq!(kept(ascii_85(b"87cURD]~>", 100).unwrap()), b"Hello");
    }

    #[test]
    fn blanks_after_a_keyword_outside_an_object_still_refuse() {
        assert!(refused(b"junk << >>stream \t\nx\nendstream\n"));
        assert!(refused(b"junk << >>stream\t\r\nx\nendstream\n"));
    }
}
