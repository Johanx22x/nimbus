// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks every stream of a PDF before the PDF library reads the file.
//!
//! The library decompresses streams without a limit of its own: a few
//! kilobytes of Flate data can ask for gigabytes, and the cross-reference
//! and object streams are decompressed while the file opens. So the raw
//! bytes are scanned first for every `stream` keyword after a dictionary,
//! and each stream's filters are run here with a cap, counting what they
//! produce and keeping nothing but what a later filter needs. A file with
//! a stream past [`PdfLimits::max_stream_size`], or streams adding up to
//! more than [`PdfLimits::max_total_streams`], is refused.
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
use memchr::memmem;

use crate::ReaderError;
use crate::limits::PdfLimits;

/// The window Flate is retried from: references before the start of the
/// data read zeros, as in the library.
static ZERO_WINDOW: [u8; 32 * 1024] = [0; 32 * 1024];

/// How far back from `stream` a dictionary may start.
const DICT_SEARCH: usize = 64 * 1024;

/// Refuses a file whose streams decompress past `limits`.
///
/// Linear in the file: each `endstream` is searched for once, and a
/// dictionary is looked for no further back than the previous stream.
/// When its filters cannot be read, or name something other than Flate
/// first, the data is also inflated as Flate, the usual bomb, and the
/// larger size counts.
pub(crate) fn check_streams(data: &[u8], limits: &PdfLimits) -> Result<(), ReaderError> {
    let mut total: u64 = 0;
    let mut count: usize = 0;
    let keyword = memmem::Finder::new(b"stream");
    let end_keyword = memmem::Finder::new(b"endstream");
    // The first `endstream` at or after a position, found once.
    let mut next_end: Option<usize> = None;
    let mut floor = 0;
    let mut from = 0;
    while let Some(found) = keyword.find(&data[from..]) {
        let at = from + found;
        from = at + 6;
        let Some(dict_end) = dict_before(data, at) else {
            continue;
        };
        count += 1;
        if count > limits.max_streams {
            return Err(ReaderError::MalformedPdf(format!(
                "more than {} streams",
                limits.max_streams
            )));
        }
        let start = skip_eol(data, at + 6);
        let end = match next_end {
            Some(end) if end >= start => end,
            _ => {
                let end = end_keyword
                    .find(&data[start..])
                    .map_or(data.len(), |e| start + e);
                next_end = Some(end);
                end
            }
        };
        let filters = dict_start(data, dict_end, floor).map_or_else(Vec::new, |dict_start| {
            filters_in(&data[dict_start..dict_end])
        });
        floor = at;
        let body = &data[start..end];
        let cap = limits.max_stream_size;
        let mut size = decoded_len(body, &filters, cap)?;
        if filters.first() != Some(&Filter::FlateDecode) {
            size = size.max(decoded_len(body, &[Filter::FlateDecode], cap)?);
        }
        total = total.saturating_add(size);
        if total > limits.max_total_streams {
            return Err(ReaderError::DecompressionBomb {
                limit: limits.max_total_streams,
            });
        }
    }
    Ok(())
}

/// Whether the file declares encryption: an `/Encrypt` key, which only a
/// trailer or a cross-reference stream holds. The library opens files
/// encrypted with an empty user password without asking, and their
/// streams cannot be checked from the raw bytes, so every encrypted file
/// is refused as protected.
pub(crate) fn is_encrypted(data: &[u8]) -> bool {
    let finder = memmem::Finder::new(b"/Encrypt");
    let mut from = 0;
    while let Some(found) = finder.find(&data[from..]) {
        let after = from + found + 8;
        // `/EncryptMetadata` and other longer names are not the key.
        if data.get(after).is_none_or(|&b| is_delimiter(b)) {
            return true;
        }
        from = after;
    }
    false
}

/// What `data` decodes to through `filters`, in bytes, refusing more than
/// `cap` at any step. Stops at the first image filter.
pub(crate) fn decoded_len(data: &[u8], filters: &[Filter], cap: u64) -> Result<u64, ReaderError> {
    let mut current: Cow<'_, [u8]> = Cow::Borrowed(data);
    for (i, filter) in filters.iter().enumerate() {
        // Only the last expanding filter can count without keeping.
        let keep = filters[i + 1..].iter().any(|f| !is_image_filter(*f));
        let out = match filter {
            Filter::AsciiHexDecode => Output::Kept(ascii_hex(&current)),
            Filter::Ascii85Decode => Output::Kept(ascii_85(&current, cap)?),
            Filter::FlateDecode => flate(&current, cap, keep)?,
            Filter::LzwDecode => lzw(&current, cap, keep)?,
            Filter::RunLengthDecode => run_length(&current, cap, keep)?,
            Filter::Crypt => continue,
            Filter::CcittFaxDecode
            | Filter::Jbig2Decode
            | Filter::DctDecode
            | Filter::JpxDecode => break,
        };
        match out {
            Output::Kept(bytes) => current = Cow::Owned(bytes),
            Output::Counted(len) => return Ok(len),
        }
    }
    Ok(current.len() as u64)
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
}

fn bomb(cap: u64) -> ReaderError {
    ReaderError::DecompressionBomb { limit: cap }
}

/// The end of the dictionary right before the `stream` keyword at `at`,
/// past its `>>`, if there is one: `endstream` and the word in text or
/// binary data have none.
fn dict_before(data: &[u8], at: usize) -> Option<usize> {
    let mut i = at;
    while i > 0 && is_white(data[i - 1]) {
        i -= 1;
    }
    (i >= 2 && &data[i - 2..i] == b">>").then_some(i)
}

/// The start of the dictionary that ends at `end` (just past its `>>`),
/// matching nested `<<` and `>>`, found no further back than `floor`.
fn dict_start(data: &[u8], end: usize, floor: usize) -> Option<usize> {
    let floor = end.saturating_sub(DICT_SEARCH).max(floor);
    let mut depth = 0usize;
    let mut i = end;
    while i >= floor + 2 {
        match &data[i - 2..i] {
            b">>" => {
                depth += 1;
                i -= 2;
            }
            b"<<" => {
                depth = depth.checked_sub(1)?;
                i -= 2;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i -= 1,
        }
    }
    None
}

/// The filters a stream dictionary names under `/Filter`. A filter given
/// as an indirect reference is not followed: it is taken as Flate.
fn filters_in(dict: &[u8]) -> Vec<Filter> {
    let Some(at) = memmem::find(dict, b"/Filter") else {
        return Vec::new();
    };
    let mut rest = &dict[at + 7..];
    if rest.first().is_some_and(|&b| !is_delimiter(b)) {
        return Vec::new();
    }
    rest = trim_start(rest);
    match rest.first() {
        Some(b'/') => name_at(rest).and_then(filter_named).into_iter().collect(),
        Some(b'[') => {
            let mut out = Vec::new();
            let mut list = trim_start(&rest[1..]);
            while let Some(b'/') = list.first() {
                let Some(name) = name_at(list) else { break };
                if let Some(filter) = filter_named(name) {
                    out.push(filter);
                }
                list = trim_start(&list[1 + name.len()..]);
            }
            out
        }
        // An indirect reference: count it as the worst case.
        _ => vec![Filter::FlateDecode],
    }
}

/// The name (without its slash) that starts `bytes` at a `/`.
fn name_at(bytes: &[u8]) -> Option<&[u8]> {
    let body = bytes.get(1..)?;
    let len = body
        .iter()
        .position(|&b| is_delimiter(b))
        .unwrap_or(body.len());
    Some(&body[..len])
}

fn filter_named(name: &[u8]) -> Option<Filter> {
    Some(match name {
        b"ASCIIHexDecode" | b"AHx" => Filter::AsciiHexDecode,
        b"ASCII85Decode" | b"A85" => Filter::Ascii85Decode,
        b"LZWDecode" | b"LZW" => Filter::LzwDecode,
        b"FlateDecode" | b"Fl" => Filter::FlateDecode,
        b"RunLengthDecode" | b"RL" => Filter::RunLengthDecode,
        b"CCITTFaxDecode" | b"CCF" => Filter::CcittFaxDecode,
        b"JBIG2Decode" => Filter::Jbig2Decode,
        b"DCTDecode" | b"DCT" => Filter::DctDecode,
        b"JPXDecode" => Filter::JpxDecode,
        b"Crypt" => Filter::Crypt,
        _ => return None,
    })
}

fn skip_eol(data: &[u8], at: usize) -> usize {
    match data.get(at..at + 2) {
        Some(b"\r\n") => at + 2,
        _ if matches!(data.get(at), Some(b'\n' | b'\r')) => at + 1,
        _ => at.min(data.len()),
    }
}

fn trim_start(bytes: &[u8]) -> &[u8] {
    let skip = bytes
        .iter()
        .position(|&b| !is_white(b))
        .unwrap_or(bytes.len());
    &bytes[skip..]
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
/// and once more from a zeroed window if the first pass fails.
fn flate(data: &[u8], cap: u64, keep: bool) -> Result<Output, ReaderError> {
    let body = match data {
        [cmf, flg, body @ ..]
            if cmf & 0x0f == 0x08
                && (u16::from(*cmf) << 8 | u16::from(*flg)).is_multiple_of(31)
                && flg & 0x20 == 0 =>
        {
            body
        }
        _ => data,
    };
    match inflate(body, cap, keep, false)? {
        Ok(out) => Ok(out),
        Err(partial) => {
            let retry = inflate(body, cap, keep, true)?;
            // The library keeps the partial output when both passes fail.
            Ok(retry.unwrap_or(partial))
        }
    }
}

/// One inflate pass. `Ok(Err(..))` is a corrupt stream, with what it gave
/// before failing.
fn inflate(
    mut data: &[u8],
    cap: u64,
    keep: bool,
    zero_window: bool,
) -> Result<Result<Output, Output>, ReaderError> {
    let mut inflater = Decompress::new(false);
    if zero_window && inflater.set_dictionary(&ZERO_WINDOW).is_err() {
        return Ok(Err(Output::Counted(0)));
    }
    let mut buffer = vec![0u8; 16 * 1024];
    let mut kept = Vec::new();
    let mut produced: u64 = 0;
    loop {
        let (before_in, before_out) = (inflater.total_in(), inflater.total_out());
        let result = inflater.decompress(data, &mut buffer, FlushDecompress::Finish);
        let consumed = usize::try_from(inflater.total_in() - before_in).unwrap_or(data.len());
        let made = usize::try_from(inflater.total_out() - before_out).unwrap_or(0);
        data = data.get(consumed..).unwrap_or_default();
        produced += made as u64;
        if produced > cap {
            return Err(bomb(cap));
        }
        if keep {
            kept.extend_from_slice(&buffer[..made]);
        }
        let mut out = || {
            if keep {
                Output::Kept(std::mem::take(&mut kept))
            } else {
                Output::Counted(produced)
            }
        };
        match result {
            Ok(Status::Ok | Status::BufError) if consumed != 0 || made != 0 => {}
            Ok(_) => return Ok(Ok(out())),
            Err(_) => return Ok(Err(out())),
        }
    }
}

/// LZW as the library reads it: 4096 entries, codes of 9 to 12 bits, and
/// early change unless the parameters say otherwise. Both settings are
/// tried, as the parameters are not read here, and the larger result
/// counts.
fn lzw(data: &[u8], cap: u64, keep: bool) -> Result<Output, ReaderError> {
    let early = lzw_pass(data, cap, keep, true)?;
    let late = lzw_pass(data, cap, keep, false)?;
    Ok(if late.len() > early.len() {
        late
    } else {
        early
    })
}

fn lzw_pass(data: &[u8], cap: u64, keep: bool, early_change: bool) -> Result<Output, ReaderError> {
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
    Ok(if keep {
        Output::Kept(out)
    } else {
        Output::Counted(produced)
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
fn run_length(data: &[u8], cap: u64, keep: bool) -> Result<Output, ReaderError> {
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
    Ok(if keep {
        Output::Kept(out)
    } else {
        Output::Counted(produced)
    })
}

/// `ASCIIHex` decoding: never longer than its input.
fn ascii_hex(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut high: Option<u8> = None;
    for &b in data {
        if b == b'>' {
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
    out
}

/// ASCII85 decoding: `z` stands for four zero bytes, so the output can be
/// four times the input, and is capped.
fn ascii_85(data: &[u8], cap: u64) -> Result<Vec<u8>, ReaderError> {
    let mut out = Vec::new();
    let mut group = [0u8; 5];
    let mut n = 0;
    let push = |out: &mut Vec<u8>, bytes: &[u8]| -> Result<(), ReaderError> {
        out.extend_from_slice(bytes);
        if out.len() as u64 > cap {
            Err(bomb(cap))
        } else {
            Ok(())
        }
    };
    for &b in data {
        match b {
            b'~' => break,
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
    Ok(out)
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
        assert_eq!(ascii_hex(b"48 65 6c6C6f7>"), b"Hellop");
        assert_eq!(ascii_85(b"87cURDZ~>", 100).unwrap(), b"Hello");
        assert_eq!(ascii_85(b"z~>", 100).unwrap(), [0; 4]);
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
        let mut data = b">>stream\n".repeat(200_000);
        data.extend(std::iter::repeat_n(b'x', 1 << 20));
        let started = std::time::Instant::now();
        // Each stream runs to the end of the file, so together they count
        // as a bomb; what matters is that the answer comes quickly.
        let checked = check_streams(&data, &PdfLimits::default());
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
        assert!(matches!(
            checked,
            Err(ReaderError::DecompressionBomb { .. })
        ));
        let limits = PdfLimits {
            max_total_streams: u64::MAX,
            ..PdfLimits::default()
        };
        let started = std::time::Instant::now();
        assert!(check_streams(&data, &limits).is_ok());
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    #[test]
    fn endstream_and_words_in_data_are_not_streams() {
        let mut data = stream("", b"a stream of words");
        data.extend_from_slice(b"stream without a dictionary");
        assert!(check_streams(&data, &small()).is_ok());
    }

    #[test]
    fn encryption_is_found_by_its_key_only() {
        assert!(is_encrypted(b"trailer << /Root 1 0 R /Encrypt 5 0 R >>"));
        assert!(is_encrypted(b"<</Encrypt<</V 4>>>>"));
        assert!(!is_encrypted(b"<< /EncryptMetadata false >>"));
        assert!(!is_encrypted(b"trailer << /Root 1 0 R >>"));
    }
}
