// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Media containers, recognised by their first bytes.
//!
//! A video file from a torrent or the library is shown to the player only
//! when [`sniff`] recognises its container. Names and extensions are never
//! trusted: a playlist, an edit list or a web page renamed to `.mkv` would
//! otherwise make the player open other files or hosts. Only Matroska,
//! `WebM` and MP4 are recognised; everything else is "not playable".
//!
//! What the check does not do: it reads the header only. A Matroska file
//! that links external segments still passes, and so does a file whose
//! header is followed by a playlist or session description. What stops
//! those is the player: `--access-references=no`, and a demuxer forced to
//! the container found here, so the player never probes by content (see
//! the security baseline). The check only makes sure the header is one the
//! player's own reader for that container takes, so that reader is the
//! one that opens it.

/// How many leading bytes [`sniff`] looks at. Bytes past it are ignored,
/// so a caller may pass a whole piece or a whole file.
pub const SNIFF_LEN: usize = 4096;

/// A container format the player is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Container {
    /// Matroska (`.mkv`, `.mka`).
    Matroska,
    /// `WebM`, the Matroska subset (`.webm`).
    WebM,
    /// MP4, the ISO base media file format (`.mp4`, `.m4v`).
    Mp4,
}

impl Container {
    /// Stable lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Matroska => "matroska",
            Self::WebM => "webm",
            Self::Mp4 => "mp4",
        }
    }

    /// The extension a video file in this container is given when placed,
    /// without the dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Matroska => "mkv",
            Self::WebM => "webm",
            Self::Mp4 => "mp4",
        }
    }
}

/// The container of a file from its first bytes, or `None` when it is not
/// one the player is given.
///
/// Only the first [`SNIFF_LEN`] bytes are read; a header cut off by the
/// end of `bytes` is refused.
///
/// - Matroska and `WebM`: the EBML magic `1A 45 DF A3`, a well-formed EBML
///   header of at most 1 KiB whose one `DocType` is `matroska` or `webm`,
///   whose version and length fields hold values the player's Matroska
///   reader takes, then the Segment element right after it.
/// - MP4: an `ftyp` box at offset 4, 16 bytes to 1 KiB long and whole
///   4-byte brands, whose major brand is a video brand from the allowlist,
///   or whose compatible brands hold one and whose major brand is not an
///   audio-only or image brand. Audio-only MP4 (`M4A `, audiobooks) is
///   refused: it is never an episode. Movie files of the older `qt  `
///   brand are refused too.
#[must_use]
pub fn sniff(bytes: &[u8]) -> Option<Container> {
    let prefix = &bytes[..bytes.len().min(SNIFF_LEN)];
    matroska(prefix).or_else(|| mp4(prefix))
}

const EBML: u32 = 0x1A45_DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;

/// The longest EBML header accepted, magic included. Real headers are
/// under 100 bytes. Keeping it well inside the 2 KiB that libavformat
/// probes first means its Matroska probe always sees the whole header
/// and scores highest, so no other format can win on bytes placed inside
/// a long header.
const MAX_EBML_HEADER: usize = 1024;

/// Header fields mpv's own Matroska reader checks, and the values it
/// takes (checked against mpv 0.41 and 0.42): `EBMLReadVersion`,
/// `EBMLMaxIDLength`, `EBMLMaxSizeLength`, `DocTypeReadVersion`. A header that reader
/// refuses would make mpv try its other readers, which probe by content:
/// a long header holding a session description was opened as one, and
/// mpv bound UDP ports for it. Each field may appear at most once.
const HEADER_FIELDS: [(u32, u64, u64); 4] = [
    (0x42F7, 1, 1),
    (0x42F2, 4, 4),
    (0x42F3, 1, 8),
    (0x4285, 1, 2),
];

/// Reads EBML variable-length integers, never past the end of its bytes.
struct Ebml<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Ebml<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// A variable-length integer of at most `max_len` bytes: its length
    /// and its raw bytes as a big-endian number, marker bit included.
    fn vint(&mut self, max_len: u32) -> Option<(u32, u64)> {
        let first = *self.bytes.get(self.pos)?;
        // The count of leading zeros says how many more bytes follow; a
        // zero first byte would need more than 8.
        let len = first.leading_zeros() + 1;
        if first == 0 || len > max_len {
            return None;
        }
        let end = self.pos.checked_add(usize::try_from(len).ok()?)?;
        let raw = self
            .bytes
            .get(self.pos..end)?
            .iter()
            .fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
        self.pos = end;
        Some((len, raw))
    }

    /// An element id: 1 to 4 bytes, kept with its marker bit, as the
    /// specification writes ids.
    fn id(&mut self) -> Option<u32> {
        let (_, raw) = self.vint(4)?;
        u32::try_from(raw).ok()
    }

    /// An element size: 1 to 8 bytes, the marker bit cleared. `None` for
    /// the reserved all-ones value ("unknown size") unless `unknown_ok`,
    /// which then gives `u64::MAX`.
    fn size(&mut self, unknown_ok: bool) -> Option<u64> {
        let (len, raw) = self.vint(8)?;
        let bits = 7 * len;
        let mask = (1u64 << bits) - 1;
        let value = raw & mask;
        if value == mask {
            return unknown_ok.then_some(u64::MAX);
        }
        Some(value)
    }

    /// The `size` bytes after the cursor, which move past them.
    fn take(&mut self, size: u64) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(usize::try_from(size).ok()?)?;
        let body = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(body)
    }
}

/// An EBML unsigned integer: 1 to 8 bytes, big-endian. An empty one is
/// refused rather than read as its default.
fn uint(body: &[u8]) -> Option<u64> {
    if body.is_empty() || body.len() > 8 {
        return None;
    }
    Some(body.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

fn matroska(prefix: &[u8]) -> Option<Container> {
    let mut top = Ebml::new(prefix);
    if top.id()? != EBML {
        return None;
    }
    let size = top.size(false)?;
    let mut header = Ebml::new(top.take(size)?);
    if top.pos > MAX_EBML_HEADER {
        return None;
    }
    let mut doc_type = None;
    let mut seen = [false; HEADER_FIELDS.len()];
    // Every child takes at least two bytes, so this ends.
    while !header.at_end() {
        let id = header.id()?;
        let size = header.size(false)?;
        let body = header.take(size)?;
        if id == DOC_TYPE {
            if doc_type.replace(body).is_some() {
                return None;
            }
        } else if let Some(i) = HEADER_FIELDS.iter().position(|f| f.0 == id) {
            let (_, low, high) = HEADER_FIELDS[i];
            if std::mem::replace(&mut seen[i], true) || !(low..=high).contains(&uint(body)?) {
                return None;
            }
        }
    }
    // EBML strings may be padded with zero bytes.
    let doc_type = doc_type?;
    let doc_type = &doc_type[..doc_type.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)];
    let container = match doc_type {
        b"matroska" => Container::Matroska,
        b"webm" => Container::WebM,
        _ => return None,
    };
    // The Segment comes right after the header, as mpv's reader wants it;
    // its size may be unknown (a live recording).
    if top.id()? != SEGMENT {
        return None;
    }
    top.size(true)?;
    Some(container)
}

/// The longest `ftyp` box accepted: 252 compatible brands.
const MAX_FTYP: usize = 1024;

/// Major or compatible brands of MP4 video.
const VIDEO_BRANDS: [&[u8; 4]; 11] = [
    b"isom", b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1", b"dash",
    b"M4V ",
];

/// Major brands refused even when a compatible brand is a video one:
/// audio-only and protected audio, images and image sequences, and the
/// older `qt  ` movie brand. The JPEG 2000 and JPEG XL brands are images
/// too, and libavformat's MP4 probe scores them so low that another
/// format could win on the bytes that follow.
const REFUSED_MAJOR: [&[u8; 4]; 19] = [
    b"M4A ", b"M4B ", b"M4P ", b"F4A ", b"F4B ", b"heic", b"heix", b"heim", b"heis", b"hevc",
    b"hevx", b"mif1", b"msf1", b"avif", b"avis", b"qt  ", b"jp2 ", b"jpx ", b"jxl ",
];

fn mp4(prefix: &[u8]) -> Option<Container> {
    let size: [u8; 4] = prefix.get(0..4)?.try_into().ok()?;
    if prefix.get(4..8)? != b"ftyp" {
        return None;
    }
    // A size of 0 (to the end of the file) or 1 (a 64-bit size follows)
    // falls below 16 and is refused: a real `ftyp` box is small.
    let size = usize::try_from(u32::from_be_bytes(size)).ok()?;
    if !(16..=MAX_FTYP).contains(&size) || size % 4 != 0 {
        return None;
    }
    let ftyp = prefix.get(..size)?;
    let major = &ftyp[8..12];
    let (compatible, _) = ftyp[16..].as_chunks::<4>();
    let video = |brand: &[u8]| VIDEO_BRANDS.iter().any(|b| b.as_slice() == brand);
    let ok = video(major)
        || (!REFUSED_MAJOR.iter().any(|b| b.as_slice() == major)
            && compatible.iter().any(|brand| video(brand)));
    ok.then_some(Container::Mp4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_length_integers() {
        // Ids keep their marker; sizes drop it.
        assert_eq!(Ebml::new(&[0x1A, 0x45, 0xDF, 0xA3]).id(), Some(EBML));
        assert_eq!(Ebml::new(&[0x81]).size(false), Some(1));
        assert_eq!(Ebml::new(&[0x40, 0x02]).size(false), Some(2));
        assert_eq!(
            Ebml::new(&[0x01, 0, 0, 0, 0, 0, 0, 0x05]).size(false),
            Some(5)
        );
        // Unknown sizes, at every length.
        assert_eq!(Ebml::new(&[0xFF]).size(false), None);
        assert_eq!(Ebml::new(&[0x7F, 0xFF]).size(true), Some(u64::MAX));
        assert_eq!(
            Ebml::new(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).size(false),
            None
        );
        // Too long, cut short, empty.
        assert_eq!(Ebml::new(&[0x00, 0x81]).size(false), None);
        assert_eq!(Ebml::new(&[0x08, 0, 0, 0, 0]).id(), None);
        assert_eq!(Ebml::new(&[0x40]).size(false), None);
        assert_eq!(Ebml::new(&[]).id(), None);
        // A size past the bytes is not taken.
        let mut r = Ebml::new(&[1, 2]);
        assert_eq!(r.take(3), None);
        assert_eq!(r.take(u64::MAX), None);
        assert_eq!(r.take(2), Some(&[1u8, 2][..]));
    }

    #[test]
    fn unsigned_integers() {
        assert_eq!(uint(&[1]), Some(1));
        assert_eq!(uint(&[0, 0, 0, 0, 0, 0, 1, 2]), Some(0x102));
        assert_eq!(uint(&[0xFF; 8]), Some(u64::MAX));
        assert_eq!(uint(&[]), None);
        assert_eq!(uint(&[0; 9]), None);
    }
}
