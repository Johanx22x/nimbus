// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The messages: versioned, fixed size per kind, little-endian.
//!
//! Each message is the data of one `sendmsg` on the `SOCK_SEQPACKET`
//! socketpair. Only [`ToTeno::FrameReady`] carries fds (`SCM_RIGHTS`,
//! one per plane, in plane order); every other message carries none.
//!
//! Every message starts with the same 16-byte header:
//!
//! ```text
//! offset size field
//!      0    4 magic     b"TNFP"
//!      4    2 version   2
//!      6    2 kind      see below; the two directions use disjoint values
//!      8    4 length    the whole message, header included
//!     12    4 reserved  0
//! ```
//!
//! The bodies, after the header (offsets from the start of the message):
//!
//! ```text
//! Teno -> helper
//!   0x0001 Hello          24   16 min_version u16, 18 max_version u16, 20 reserved u32
//!   0x0002 SetSize        32   16 serial, 20 width, 24 height, 28 reserved (u32 each)
//!   0x0003 Formats      2080   16 main_device u64, 24 count u32, 28 reserved u32,
//!                              32 entries[128] { fourcc u32, reserved u32, modifier u64 }
//!   0x0004 FrameReleased  32   16 slot u32, 20 reserved u32, 24 sequence u64
//!   0x0005 Shutdown       16   (header only)
//!   0x0006 FramePresented 48   16 slot u32, 20 fate u32, 24 sequence u64,
//!                              32 time_ns u64, 40 reserved u32, 44 serial u32
//! helper -> Teno
//!   0x0101 Hello          24   16 version u16, 18 reserved u16, 20 pool_slots u32
//!   0x0102 FrameReady    104   16 slot, 20 width, 24 height, 28 fourcc (u32 each),
//!                              32 modifier u64, 40 n_planes u32, 44 reserved u32,
//!                              48 planes[4] { offset u32, stride u32 },
//!                              80 pts_ns u64, 88 duration_ns u64, 96 sequence u64
//!   0x0103 PoolReset      24   16 serial u32, 20 reserved u32
//!   0x0104 Error          24   16 code u32, 20 detail u32
//! ```
//!
//! Parsing is strict, so that every accepted message re-encodes to the
//! same bytes and a future version can never be misread as this one:
//! the size must be exactly the kind's, the length field must say the
//! same, reserved bytes and unused array entries must be zero, and an
//! unknown magic, version, kind or error code is an error. Parsing only
//! checks the encoding; whether a frame's values are acceptable is
//! [`validate`](mod@crate::validate)'s job.
//!
//! **Versions.** Both hellos keep this layout in every future version,
//! so peers of different versions can always read each other's hello:
//! a hello parses whatever version its header says, and the peer that
//! reads it judges the versions in its body. Any other message of
//! another version is [`ParseError::UnsupportedVersion`].
//! Teno says which versions it speaks; the helper answers with the one
//! it picked ([`choose_version`]), and both use it from then on. Only
//! version 2 exists: it added [`ToHelper::FramePresented`] and gave
//! [`FrameReady::pts_ns`] a value (spike S5e). Version 1 is not spoken:
//! Teno and the helper are built from one tree.

/// Magic bytes at the start of every message.
pub const MAGIC: [u8; 4] = *b"TNFP";
/// The protocol version this crate speaks, and the only one it parses.
pub const VERSION: u16 = 2;
/// Size of the common header.
pub const HEADER_LEN: usize = 16;
/// Most planes any DRM format has, and smithay's `MAX_PLANES`.
pub const MAX_PLANES: usize = 4;
/// Most buffers the helper's pool may have.
pub const MAX_SLOTS: u32 = 4;
/// Most format and modifier pairs one [`FormatList`] carries. Teno's
/// allow-list is 8 formats, and niri on NVIDIA advertises 13 usable
/// modifiers for each: 104 pairs.
pub const MAX_FORMATS: usize = 128;
/// The longest message, [`ToHelper::Formats`]. A receive buffer one byte
/// longer shows any longer message as truncated.
pub const MAX_MESSAGE_LEN: usize = FORMATS_LEN;

const HELLO_LEN: usize = 24;
const SET_SIZE_LEN: usize = 32;
const FORMAT_ENTRY_LEN: usize = 16;
const FORMATS_LEN: usize = 32 + MAX_FORMATS * FORMAT_ENTRY_LEN;
const FRAME_RELEASED_LEN: usize = 32;
const SHUTDOWN_LEN: usize = HEADER_LEN;
const FRAME_PRESENTED_LEN: usize = 48;
const FRAME_READY_LEN: usize = 104;
const POOL_RESET_LEN: usize = 24;
const ERROR_LEN: usize = 24;

mod kind {
    pub const HELPER_HELLO: u16 = 0x0001;
    pub const SET_SIZE: u16 = 0x0002;
    pub const FORMATS: u16 = 0x0003;
    pub const FRAME_RELEASED: u16 = 0x0004;
    pub const SHUTDOWN: u16 = 0x0005;
    pub const FRAME_PRESENTED: u16 = 0x0006;
    pub const TENO_HELLO: u16 = 0x0101;
    pub const FRAME_READY: u16 = 0x0102;
    pub const POOL_RESET: u16 = 0x0103;
    pub const ERROR: u16 = 0x0104;
}

/// A size in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Size {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// One plane as the helper describes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plane {
    /// Byte offset of the plane in its dmabuf.
    pub offset: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// A DRM format (fourcc) and a format modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FormatPair {
    /// `DRM_FORMAT_*` code.
    pub fourcc: u32,
    /// `DRM_FORMAT_MOD_*` code.
    pub modifier: u64,
}

/// The pairs the helper may allocate in, best first, and the device to
/// allocate on: the compositor's feedback intersected with Teno's
/// allow-list (built by [`FormatList::from_feedback`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatList {
    pub(crate) main_device: u64,
    pub(crate) pairs: Vec<FormatPair>,
}

/// More than [`MAX_FORMATS`] pairs were given to [`FormatList::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooManyFormats(pub usize);

impl std::fmt::Display for TooManyFormats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} format pairs, at most {MAX_FORMATS} fit", self.0)
    }
}

impl std::error::Error for TooManyFormats {}

impl FormatList {
    /// A list of at most [`MAX_FORMATS`] pairs.
    ///
    /// # Errors
    ///
    /// [`TooManyFormats`] if there are more.
    pub fn new(main_device: u64, pairs: Vec<FormatPair>) -> Result<FormatList, TooManyFormats> {
        if pairs.len() > MAX_FORMATS {
            return Err(TooManyFormats(pairs.len()));
        }
        Ok(FormatList { main_device, pairs })
    }

    /// The compositor's main device (`dev_t`), the one to allocate on.
    #[must_use]
    pub fn main_device(&self) -> u64 {
        self.main_device
    }

    /// The pairs, best first.
    #[must_use]
    pub fn pairs(&self) -> &[FormatPair] {
        &self.pairs
    }
}

/// A message Teno sends to the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToHelper {
    /// The first message: the versions Teno speaks, `min..=max`.
    Hello {
        /// Oldest version Teno speaks, at least 1.
        min_version: u16,
        /// Newest version Teno speaks, at least `min_version`.
        max_version: u16,
    },
    /// Render at this size from now on. The helper answers with
    /// [`ToTeno::PoolReset`] carrying the same serial once every frame
    /// it sends after it has this size.
    SetSize {
        /// Teno's counter for size requests.
        serial: u32,
        /// The size wanted, in buffer pixels.
        size: Size,
    },
    /// The pairs to allocate in, and the device. Sent before the first
    /// frame and again whenever the compositor's feedback changes.
    Formats(FormatList),
    /// The compositor no longer reads this slot's buffer: the helper may
    /// draw into it again.
    FrameReleased {
        /// The pool slot.
        slot: u32,
        /// The sequence of the frame released, echoed from its
        /// [`FrameReady::sequence`]: a release for an older frame of the
        /// slot is stale and frees nothing.
        sequence: u64,
    },
    /// Stop: release everything and exit.
    Shutdown,
    /// What became of a frame on screen: one per frame Teno accepted,
    /// once known. The helper uses it for A/V sync (spike S5e); a frame
    /// of an older pool is ignored there.
    FramePresented {
        /// The size serial of the frame's pool, from its
        /// [`ToTeno::PoolReset`].
        serial: u32,
        /// The pool slot.
        slot: u32,
        /// The frame's [`FrameReady::sequence`].
        sequence: u64,
        /// Its fate.
        fate: Fate,
    },
}

/// What became of a frame Teno accepted ([`ToHelper::FramePresented`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The compositor showed it (`wp_presentation_feedback.presented`).
    Presented {
        /// When it was shown, in nanoseconds on `CLOCK_MONOTONIC`.
        ///
        /// The refresh period is not sent: nothing in the helper uses it
        /// yet (display-sync modes would), and the less Teno tells it
        /// about the output the better.
        time_ns: u64,
    },
    /// The compositor dropped it (`discarded`): another commit replaced
    /// it before it was shown.
    Discarded,
    /// Teno never committed it (stale, not ready, unmapped), or never
    /// learnt its fate.
    NotShown,
}

impl Fate {
    fn code(self) -> u32 {
        match self {
            Fate::Presented { .. } => 1,
            Fate::Discarded => 2,
            Fate::NotShown => 3,
        }
    }
}

/// Why the helper reports an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ErrorCode {
    /// Allocating or exporting a buffer failed.
    Allocation = 1,
    /// Rendering a frame failed.
    Render = 2,
    /// The media could not be played.
    Media = 3,
    /// No pair of the [`FormatList`] can be allocated on the device.
    NoUsableFormat = 4,
    /// Anything else.
    Internal = 5,
}

impl ErrorCode {
    fn from_u32(v: u32) -> Option<ErrorCode> {
        Some(match v {
            1 => ErrorCode::Allocation,
            2 => ErrorCode::Render,
            3 => ErrorCode::Media,
            4 => ErrorCode::NoUsableFormat,
            5 => ErrorCode::Internal,
            _ => return None,
        })
    }
}

/// "This slot's buffer holds a finished frame", with everything Teno
/// needs to import it. The plane fds come with the message.
///
/// Every value here comes from the untrusted helper: only
/// [`crate::validate::validate`] turns it into something importable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameReady {
    /// Pool slot, `0..pool_slots`.
    pub slot: u32,
    /// Buffer size in pixels.
    pub size: Size,
    /// `DRM_FORMAT_*` code.
    pub fourcc: u32,
    /// `DRM_FORMAT_MOD_*`, the same for every plane (the protocol's v5
    /// rule; the message cannot express anything else).
    pub modifier: u64,
    /// Planes in use, 1..=[`MAX_PLANES`]. Entries past it are zero.
    pub n_planes: u32,
    /// The planes, in plane order.
    pub planes: [Plane; MAX_PLANES],
    /// When the frame should be shown, in nanoseconds on
    /// `CLOCK_MONOTONIC`; 0 for "as soon as possible". For pacing
    /// (S5e); untrusted, so only ever a hint.
    pub pts_ns: u64,
    /// How long the frame should stay on screen, in nanoseconds; 0 if
    /// unknown. For pacing (S5e); untrusted, so only ever a hint.
    pub duration_ns: u64,
    /// The frame's number in its pool, increasing from frame to frame
    /// (so also for each slot); Teno echoes it in
    /// [`ToHelper::FrameReleased`]. Starts again with each pool.
    pub sequence: u64,
}

/// A message the helper sends to Teno.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToTeno {
    /// The answer to Teno's hello: the version picked, and the pool size.
    Hello {
        /// The version both sides use from now on.
        version: u16,
        /// Buffers in the helper's pool, 1..=[`MAX_SLOTS`].
        pool_slots: u32,
    },
    /// A frame is ready (comes with one fd per plane).
    FrameReady(FrameReady),
    /// The helper dropped its buffers and reallocated them for the
    /// [`ToHelper::SetSize`] with this serial: every slot is new, and
    /// Teno must forget the imports it holds.
    PoolReset {
        /// The serial of the size request this answers.
        serial: u32,
    },
    /// Something went wrong in the helper.
    Error {
        /// What kind of failure.
        code: ErrorCode,
        /// A number for the logs (an errno, a libmpv error code); no
        /// meaning to Teno.
        detail: u32,
    },
}

/// Why a message did not parse. Any of these ends the helper session:
/// a helper that sends them is broken or hostile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Shorter than the header.
    TooShort(usize),
    /// The first four bytes are not [`MAGIC`].
    BadMagic,
    /// A version other than [`VERSION`].
    UnsupportedVersion(u16),
    /// A kind this direction does not have.
    UnknownKind(u16),
    /// The size is not the kind's.
    WrongSize {
        /// The kind's size.
        expected: usize,
        /// What arrived.
        got: usize,
    },
    /// The length field does not match the kind's size.
    BadLengthField(u32),
    /// A reserved byte or an unused entry at this offset is not zero.
    NonZero(usize),
    /// A hello's version range is empty or starts at 0.
    BadVersionRange {
        /// The range's start.
        min: u16,
        /// The range's end.
        max: u16,
    },
    /// The helper's hello picked version 0.
    BadVersion(u16),
    /// A pool size outside 1..=[`MAX_SLOTS`].
    PoolSlots(u32),
    /// A plane count outside 1..=[`MAX_PLANES`].
    PlaneCount(u32),
    /// More than [`MAX_FORMATS`] pairs.
    FormatCount(u32),
    /// An error code this version does not define.
    UnknownErrorCode(u32),
    /// A frame fate this version does not define.
    UnknownFate(u32),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "malformed frame protocol message: {self:?}")
    }
}

impl std::error::Error for ParseError {}

/// The version to use, given the range Teno speaks: the newest one both
/// sides know, or `None` if there is none (the helper then exits).
#[must_use]
pub fn choose_version(min_version: u16, max_version: u16) -> Option<u16> {
    // VERSION is the only one spoken (see the module docs).
    (min_version.max(VERSION)..=max_version.min(VERSION)).next_back()
}

struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u16, len: usize) -> Writer {
        let mut w = Writer(Vec::with_capacity(len));
        w.0.extend_from_slice(&MAGIC);
        w.u16(VERSION);
        w.u16(kind);
        // Every length here is a small constant.
        w.u32(u32::try_from(len).unwrap_or(u32::MAX));
        w.u32(0);
        w
    }

    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }

    fn finish(self) -> Vec<u8> {
        debug_assert_eq!(
            usize::try_from(u32::from_le_bytes([
                self.0[8], self.0[9], self.0[10], self.0[11]
            ])),
            Ok(self.0.len())
        );
        self.0
    }
}

/// Reads a message whose size was already checked.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let mut a = [0u8; N];
        a.copy_from_slice(&self.bytes[self.at..self.at + N]);
        self.at += N;
        a
    }

    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }

    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take())
    }

    /// `n` bytes that must be zero.
    fn zeros(&mut self, n: usize) -> Result<(), ParseError> {
        let start = self.at;
        self.at += n;
        match self.bytes[start..self.at].iter().position(|&b| b != 0) {
            Some(i) => Err(ParseError::NonZero(start + i)),
            None => Ok(()),
        }
    }
}

/// Checks the header and the size, and returns the kind and a reader at
/// the start of the body. `size_of` gives a kind's size, `None` for a
/// kind the direction does not have.
/// `hello` is the direction's hello kind, whose layout every version
/// keeps: it parses whatever its version.
fn header(
    bytes: &[u8],
    hello: u16,
    size_of: fn(u16) -> Option<usize>,
) -> Result<(u16, Reader<'_>), ParseError> {
    if bytes.len() < HEADER_LEN {
        return Err(ParseError::TooShort(bytes.len()));
    }
    let mut r = Reader { bytes, at: 0 };
    if r.take::<4>() != MAGIC {
        return Err(ParseError::BadMagic);
    }
    let version = r.u16();
    let kind = r.u16();
    if version != VERSION && kind != hello {
        return Err(ParseError::UnsupportedVersion(version));
    }
    let expected = size_of(kind).ok_or(ParseError::UnknownKind(kind))?;
    let length = r.u32();
    if usize::try_from(length) != Ok(expected) {
        return Err(ParseError::BadLengthField(length));
    }
    if bytes.len() != expected {
        return Err(ParseError::WrongSize {
            expected,
            got: bytes.len(),
        });
    }
    r.zeros(4)?;
    Ok((kind, r))
}

impl ToHelper {
    /// The message's bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToHelper::Hello {
                min_version,
                max_version,
            } => {
                let mut w = Writer::new(kind::HELPER_HELLO, HELLO_LEN);
                w.u16(*min_version);
                w.u16(*max_version);
                w.zeros(4);
                w.finish()
            }
            ToHelper::SetSize { serial, size } => {
                let mut w = Writer::new(kind::SET_SIZE, SET_SIZE_LEN);
                w.u32(*serial);
                w.u32(size.width);
                w.u32(size.height);
                w.zeros(4);
                w.finish()
            }
            ToHelper::Formats(list) => {
                let mut w = Writer::new(kind::FORMATS, FORMATS_LEN);
                w.u64(list.main_device);
                // At most MAX_FORMATS, by construction.
                w.u32(u32::try_from(list.pairs.len()).unwrap_or(u32::MAX));
                w.zeros(4);
                for p in &list.pairs {
                    w.u32(p.fourcc);
                    w.zeros(4);
                    w.u64(p.modifier);
                }
                w.zeros((MAX_FORMATS - list.pairs.len()) * FORMAT_ENTRY_LEN);
                w.finish()
            }
            ToHelper::FrameReleased { slot, sequence } => {
                let mut w = Writer::new(kind::FRAME_RELEASED, FRAME_RELEASED_LEN);
                w.u32(*slot);
                w.zeros(4);
                w.u64(*sequence);
                w.finish()
            }
            ToHelper::Shutdown => Writer::new(kind::SHUTDOWN, SHUTDOWN_LEN).finish(),
            ToHelper::FramePresented {
                serial,
                slot,
                sequence,
                fate,
            } => {
                let mut w = Writer::new(kind::FRAME_PRESENTED, FRAME_PRESENTED_LEN);
                w.u32(*slot);
                w.u32(fate.code());
                w.u64(*sequence);
                w.u64(match *fate {
                    Fate::Presented { time_ns } => time_ns,
                    Fate::Discarded | Fate::NotShown => 0,
                });
                w.zeros(4);
                w.u32(*serial);
                w.finish()
            }
        }
    }

    /// Parses one message, exactly as `recvmsg` returned it.
    ///
    /// # Errors
    ///
    /// A [`ParseError`] for anything that is not a well-formed message
    /// of this version going to the helper.
    pub fn parse(bytes: &[u8]) -> Result<ToHelper, ParseError> {
        let (kind, mut r) = header(bytes, kind::HELPER_HELLO, |k| match k {
            kind::HELPER_HELLO => Some(HELLO_LEN),
            kind::SET_SIZE => Some(SET_SIZE_LEN),
            kind::FORMATS => Some(FORMATS_LEN),
            kind::FRAME_RELEASED => Some(FRAME_RELEASED_LEN),
            kind::SHUTDOWN => Some(SHUTDOWN_LEN),
            kind::FRAME_PRESENTED => Some(FRAME_PRESENTED_LEN),
            _ => None,
        })?;
        Ok(match kind {
            kind::HELPER_HELLO => {
                let (min, max) = (r.u16(), r.u16());
                r.zeros(4)?;
                if min == 0 || min > max {
                    return Err(ParseError::BadVersionRange { min, max });
                }
                ToHelper::Hello {
                    min_version: min,
                    max_version: max,
                }
            }
            kind::SET_SIZE => {
                let serial = r.u32();
                let size = Size {
                    width: r.u32(),
                    height: r.u32(),
                };
                r.zeros(4)?;
                ToHelper::SetSize { serial, size }
            }
            kind::FORMATS => {
                let main_device = r.u64();
                let count = r.u32();
                r.zeros(4)?;
                let n = usize::try_from(count)
                    .ok()
                    .filter(|&n| n <= MAX_FORMATS)
                    .ok_or(ParseError::FormatCount(count))?;
                let mut pairs = Vec::with_capacity(n);
                for _ in 0..n {
                    let fourcc = r.u32();
                    r.zeros(4)?;
                    let modifier = r.u64();
                    pairs.push(FormatPair { fourcc, modifier });
                }
                r.zeros((MAX_FORMATS - n) * FORMAT_ENTRY_LEN)?;
                ToHelper::Formats(FormatList { main_device, pairs })
            }
            kind::FRAME_RELEASED => {
                let slot = r.u32();
                r.zeros(4)?;
                ToHelper::FrameReleased {
                    slot,
                    sequence: r.u64(),
                }
            }
            kind::FRAME_PRESENTED => {
                let slot = r.u32();
                let code = r.u32();
                let sequence = r.u64();
                let fate = match code {
                    1 => Fate::Presented { time_ns: r.u64() },
                    // Only a presented frame has a time.
                    2 | 3 => {
                        r.zeros(8)?;
                        if code == 2 {
                            Fate::Discarded
                        } else {
                            Fate::NotShown
                        }
                    }
                    _ => return Err(ParseError::UnknownFate(code)),
                };
                r.zeros(4)?;
                ToHelper::FramePresented {
                    serial: r.u32(),
                    slot,
                    sequence,
                    fate,
                }
            }
            _ => ToHelper::Shutdown,
        })
    }
}

impl ToTeno {
    /// The message's bytes. Plane entries past `n_planes` are written as
    /// zero whatever they hold.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToTeno::Hello {
                version,
                pool_slots,
            } => {
                let mut w = Writer::new(kind::TENO_HELLO, HELLO_LEN);
                w.u16(*version);
                w.zeros(2);
                w.u32(*pool_slots);
                w.finish()
            }
            ToTeno::FrameReady(f) => {
                let mut w = Writer::new(kind::FRAME_READY, FRAME_READY_LEN);
                w.u32(f.slot);
                w.u32(f.size.width);
                w.u32(f.size.height);
                w.u32(f.fourcc);
                w.u64(f.modifier);
                w.u32(f.n_planes);
                w.zeros(4);
                let used = usize::try_from(f.n_planes).map_or(MAX_PLANES, |n| n.min(MAX_PLANES));
                for p in &f.planes[..used] {
                    w.u32(p.offset);
                    w.u32(p.stride);
                }
                w.zeros((MAX_PLANES - used) * 8);
                w.u64(f.pts_ns);
                w.u64(f.duration_ns);
                w.u64(f.sequence);
                w.finish()
            }
            ToTeno::PoolReset { serial } => {
                let mut w = Writer::new(kind::POOL_RESET, POOL_RESET_LEN);
                w.u32(*serial);
                w.zeros(4);
                w.finish()
            }
            ToTeno::Error { code, detail } => {
                let mut w = Writer::new(kind::ERROR, ERROR_LEN);
                w.u32(*code as u32);
                w.u32(*detail);
                w.finish()
            }
        }
    }

    /// Parses one message, exactly as `recvmsg` returned it.
    ///
    /// # Errors
    ///
    /// A [`ParseError`] for anything that is not a well-formed message
    /// of this version going to Teno.
    pub fn parse(bytes: &[u8]) -> Result<ToTeno, ParseError> {
        let (kind, mut r) = header(bytes, kind::TENO_HELLO, |k| match k {
            kind::TENO_HELLO => Some(HELLO_LEN),
            kind::FRAME_READY => Some(FRAME_READY_LEN),
            kind::POOL_RESET => Some(POOL_RESET_LEN),
            kind::ERROR => Some(ERROR_LEN),
            _ => None,
        })?;
        Ok(match kind {
            kind::TENO_HELLO => {
                let version = r.u16();
                r.zeros(2)?;
                let pool_slots = r.u32();
                if version == 0 {
                    return Err(ParseError::BadVersion(version));
                }
                if pool_slots == 0 || pool_slots > MAX_SLOTS {
                    return Err(ParseError::PoolSlots(pool_slots));
                }
                ToTeno::Hello {
                    version,
                    pool_slots,
                }
            }
            kind::FRAME_READY => {
                let slot = r.u32();
                let size = Size {
                    width: r.u32(),
                    height: r.u32(),
                };
                let fourcc = r.u32();
                let modifier = r.u64();
                let n_planes = r.u32();
                r.zeros(4)?;
                let used = usize::try_from(n_planes)
                    .ok()
                    .filter(|n| (1..=MAX_PLANES).contains(n))
                    .ok_or(ParseError::PlaneCount(n_planes))?;
                let mut planes = [Plane::default(); MAX_PLANES];
                for p in &mut planes[..used] {
                    p.offset = r.u32();
                    p.stride = r.u32();
                }
                r.zeros((MAX_PLANES - used) * 8)?;
                ToTeno::FrameReady(FrameReady {
                    slot,
                    size,
                    fourcc,
                    modifier,
                    n_planes,
                    planes,
                    pts_ns: r.u64(),
                    duration_ns: r.u64(),
                    sequence: r.u64(),
                })
            }
            kind::POOL_RESET => {
                let serial = r.u32();
                r.zeros(4)?;
                ToTeno::PoolReset { serial }
            }
            _ => {
                let raw = r.u32();
                let code = ErrorCode::from_u32(raw).ok_or(ParseError::UnknownErrorCode(raw))?;
                ToTeno::Error {
                    code,
                    detail: r.u32(),
                }
            }
        })
    }

    /// How many fds must come with this message: one per plane for a
    /// frame, none for anything else.
    #[must_use]
    pub fn fd_count(&self) -> usize {
        match self {
            ToTeno::FrameReady(f) => usize::try_from(f.n_planes).unwrap_or(usize::MAX),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> FrameReady {
        let mut planes = [Plane::default(); MAX_PLANES];
        planes[0] = Plane {
            offset: 0x0102_0304,
            stride: 15360,
        };
        FrameReady {
            slot: 2,
            size: Size {
                width: 3840,
                height: 2160,
            },
            fourcc: u32::from_le_bytes(*b"AB24"),
            modifier: 0x0300_0000_00e0_8014,
            n_planes: 1,
            planes,
            pts_ns: 0x1122_3344_5566_7788,
            duration_ns: 41_708_333,
            sequence: 0x0102_0304_0506_0708,
        }
    }

    fn all_to_helper() -> Vec<ToHelper> {
        let pairs = (0..MAX_FORMATS as u64)
            .map(|i| FormatPair {
                fourcc: 0x3432_4241,
                modifier: i,
            })
            .collect();
        vec![
            ToHelper::Hello {
                min_version: 1,
                max_version: 1,
            },
            ToHelper::SetSize {
                serial: 9,
                size: Size {
                    width: 1920,
                    height: 1080,
                },
            },
            ToHelper::Formats(FormatList::new(0xe280, Vec::new()).unwrap()),
            ToHelper::Formats(FormatList::new(0xe280, pairs).unwrap()),
            ToHelper::FrameReleased {
                slot: 3,
                sequence: 11,
            },
            ToHelper::Shutdown,
            ToHelper::FramePresented {
                serial: 0x0a0b_0c0d,
                slot: 2,
                sequence: 12,
                fate: Fate::Presented {
                    time_ns: 0x0102_0304_0506_0708,
                },
            },
            ToHelper::FramePresented {
                serial: 1,
                slot: 1,
                sequence: 13,
                fate: Fate::Discarded,
            },
            ToHelper::FramePresented {
                serial: u32::MAX,
                slot: 0,
                sequence: 14,
                fate: Fate::NotShown,
            },
        ]
    }

    fn all_to_teno() -> Vec<ToTeno> {
        vec![
            ToTeno::Hello {
                version: 1,
                pool_slots: 4,
            },
            ToTeno::FrameReady(frame()),
            ToTeno::PoolReset { serial: 9 },
            ToTeno::Error {
                code: ErrorCode::NoUsableFormat,
                detail: 22,
            },
        ]
    }

    #[test]
    fn every_message_round_trips_at_its_size() {
        let sizes = [24, 32, 2080, 2080, 32, 16, 48, 48, 48];
        for (m, size) in all_to_helper().into_iter().zip(sizes) {
            let b = m.encode();
            assert_eq!(b.len(), size, "{m:?}");
            assert_eq!(ToHelper::parse(&b), Ok(m));
        }
        let sizes = [24, 104, 24, 24];
        for (m, size) in all_to_teno().into_iter().zip(sizes) {
            let b = m.encode();
            assert_eq!(b.len(), size, "{m:?}");
            assert_eq!(ToTeno::parse(&b), Ok(m));
        }
        for code in [
            ErrorCode::Allocation,
            ErrorCode::Render,
            ErrorCode::Media,
            ErrorCode::NoUsableFormat,
            ErrorCode::Internal,
        ] {
            let m = ToTeno::Error { code, detail: 0 };
            assert_eq!(ToTeno::parse(&m.encode()), Ok(m));
        }
    }

    #[test]
    fn the_frame_layout_is_the_documented_one() {
        let b = ToTeno::FrameReady(frame()).encode();
        let mut want = Vec::new();
        want.extend_from_slice(b"TNFP");
        want.extend_from_slice(&[2, 0, 0x02, 0x01, 104, 0, 0, 0, 0, 0, 0, 0]);
        want.extend_from_slice(&2u32.to_le_bytes());
        want.extend_from_slice(&3840u32.to_le_bytes());
        want.extend_from_slice(&2160u32.to_le_bytes());
        want.extend_from_slice(b"AB24");
        want.extend_from_slice(&0x0300_0000_00e0_8014u64.to_le_bytes());
        want.extend_from_slice(&1u32.to_le_bytes());
        want.extend_from_slice(&[0; 4]);
        want.extend_from_slice(&[4, 3, 2, 1]);
        want.extend_from_slice(&15360u32.to_le_bytes());
        want.extend_from_slice(&[0; 24]);
        want.extend_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        want.extend_from_slice(&41_708_333u64.to_le_bytes());
        want.extend_from_slice(&[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(b, want);
    }

    #[test]
    fn the_other_layouts_are_the_documented_ones() {
        let hello = ToHelper::Hello {
            min_version: 1,
            max_version: 3,
        };
        assert_eq!(
            hello.encode(),
            [
                b'T', b'N', b'F', b'P', 2, 0, 1, 0, 24, 0, 0, 0, 0, 0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0
            ]
        );
        let set = ToHelper::SetSize {
            serial: 5,
            size: Size {
                width: 0x0102,
                height: 0x0304,
            },
        };
        assert_eq!(
            &set.encode()[6..],
            [
                2, 0, 32, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 2, 1, 0, 0, 4, 3, 0, 0, 0, 0, 0, 0
            ]
        );
        let list = FormatList::new(
            0x0a0b,
            vec![FormatPair {
                fourcc: 0x11,
                modifier: 0x22,
            }],
        )
        .unwrap();
        let b = ToHelper::Formats(list).encode();
        assert_eq!(&b[6..12], [3, 0, 0x20, 0x08, 0, 0]);
        assert_eq!(
            &b[16..48],
            [
                0x0b, 0x0a, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0x11, 0, 0, 0, 0, 0, 0, 0,
                0x22, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert!(b[48..].iter().all(|&x| x == 0));
        let rel = ToHelper::FrameReleased {
            slot: 3,
            sequence: 0x0102,
        }
        .encode();
        assert_eq!(
            &rel[6..],
            [
                4, 0, 32, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(
            &ToHelper::Shutdown.encode()[6..],
            [5, 0, 16, 0, 0, 0, 0, 0, 0, 0]
        );
        let hello = ToTeno::Hello {
            version: 2,
            pool_slots: 3,
        };
        assert_eq!(
            &hello.encode()[6..],
            [1, 1, 24, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]
        );
        let reset = ToTeno::PoolReset { serial: 7 }.encode();
        assert_eq!(
            &reset[6..],
            [3, 1, 24, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0]
        );
        let err = ToTeno::Error {
            code: ErrorCode::Media,
            detail: 0x0102,
        };
        assert_eq!(
            &err.encode()[6..],
            [4, 1, 24, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 2, 1, 0, 0]
        );
    }

    #[test]
    fn the_presented_layout_is_the_documented_one() {
        let presented = ToHelper::FramePresented {
            serial: 0x0809,
            slot: 3,
            sequence: 0x0102,
            fate: Fate::Presented {
                time_ns: 0x0a0b_0c0d,
            },
        }
        .encode();
        assert_eq!(
            &presented[6..],
            [
                6, 0, 48, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0,
                0x0d, 0x0c, 0x0b, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0, 9, 8, 0, 0
            ]
        );
        for (fate, code) in [(Fate::Discarded, 2), (Fate::NotShown, 3)] {
            let b = ToHelper::FramePresented {
                serial: 0x0809,
                slot: 3,
                sequence: 0x0102,
                fate,
            }
            .encode();
            assert_eq!(&b[16..24], [3, 0, 0, 0, code, 0, 0, 0]);
            assert!(b[32..44].iter().all(|&x| x == 0));
            assert_eq!(&b[44..], [9, 8, 0, 0]);
        }
    }

    #[test]
    fn unused_planes_are_written_as_zero() {
        let mut f = frame();
        f.planes[3] = Plane {
            offset: 1,
            stride: 2,
        };
        let b = ToTeno::FrameReady(f).encode();
        assert!(b[56..80].iter().all(|&x| x == 0));
        let mut all = frame();
        all.n_planes = 4;
        all.planes = [Plane {
            offset: 8,
            stride: 64,
        }; MAX_PLANES];
        let m = ToTeno::FrameReady(all);
        assert_eq!(ToTeno::parse(&m.encode()), Ok(m));
    }

    fn frame_bytes() -> Vec<u8> {
        ToTeno::FrameReady(frame()).encode()
    }

    #[test]
    fn too_short() {
        for n in [0, 1, HEADER_LEN - 1] {
            assert_eq!(
                ToTeno::parse(&frame_bytes()[..n]),
                Err(ParseError::TooShort(n))
            );
            assert_eq!(
                ToHelper::parse(&frame_bytes()[..n]),
                Err(ParseError::TooShort(n))
            );
        }
    }

    #[test]
    fn bad_magic() {
        for at in 0..4 {
            let mut b = frame_bytes();
            b[at] ^= 0x20;
            assert_eq!(ToTeno::parse(&b), Err(ParseError::BadMagic));
        }
    }

    #[test]
    fn unsupported_version() {
        let mut b = frame_bytes();
        b[4] = 1;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::UnsupportedVersion(1)));
        b[4] = 3;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::UnsupportedVersion(3)));
        b[4] = 0;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::UnsupportedVersion(0)));
        let mut b = ToHelper::Shutdown.encode();
        b[5] = 1;
        assert_eq!(
            ToHelper::parse(&b),
            Err(ParseError::UnsupportedVersion(0x0102))
        );
    }

    #[test]
    fn a_hello_of_any_version_parses() {
        // Peers of other versions read each other's hello, and judge
        // the versions in its body.
        for v in [0u16, 1, 3, u16::MAX] {
            let hello = ToTeno::Hello {
                version: 1,
                pool_slots: 2,
            };
            let mut b = hello.encode();
            b[4..6].copy_from_slice(&v.to_le_bytes());
            assert_eq!(ToTeno::parse(&b), Ok(hello), "{v}");
            let hello = ToHelper::Hello {
                min_version: 1,
                max_version: 3,
            };
            let mut b = hello.encode();
            b[4..6].copy_from_slice(&v.to_le_bytes());
            assert_eq!(ToHelper::parse(&b), Ok(hello), "{v}");
        }
        // Only its own direction's hello.
        let mut b = ToTeno::Hello {
            version: 1,
            pool_slots: 2,
        }
        .encode();
        b[4] = 1;
        assert_eq!(ToHelper::parse(&b), Err(ParseError::UnsupportedVersion(1)));
    }

    #[test]
    fn unknown_kind_and_the_wrong_direction() {
        // Every message is rejected by the other direction's parser.
        for m in all_to_teno() {
            let b = m.encode();
            assert!(
                matches!(ToHelper::parse(&b), Err(ParseError::UnknownKind(_))),
                "{m:?}"
            );
        }
        for m in all_to_helper() {
            let b = m.encode();
            assert!(
                matches!(ToTeno::parse(&b), Err(ParseError::UnknownKind(_))),
                "{m:?}"
            );
        }
        let mut b = frame_bytes();
        b[6] = 0x05;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::UnknownKind(0x0105)));
        b[6] = 0x00;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::UnknownKind(0x0100)));
        let mut b = ToHelper::Shutdown.encode();
        b[6] = 0x07;
        assert_eq!(ToHelper::parse(&b), Err(ParseError::UnknownKind(7)));
        b[6] = 0x00;
        assert_eq!(ToHelper::parse(&b), Err(ParseError::UnknownKind(0)));
    }

    #[test]
    fn bad_length_field() {
        let mut b = frame_bytes();
        b[8] = 95;
        assert_eq!(ToTeno::parse(&b), Err(ParseError::BadLengthField(95)));
        let mut b = frame_bytes();
        b[11] = 1;
        assert_eq!(
            ToTeno::parse(&b),
            Err(ParseError::BadLengthField(0x0100_0068))
        );
    }

    #[test]
    fn wrong_size_trailing_bytes_included() {
        let mut b = frame_bytes();
        b.push(0);
        assert_eq!(
            ToTeno::parse(&b),
            Err(ParseError::WrongSize {
                expected: 104,
                got: 105
            })
        );
        b.truncate(103);
        assert_eq!(
            ToTeno::parse(&b),
            Err(ParseError::WrongSize {
                expected: 104,
                got: 103
            })
        );
        let mut b = ToHelper::Shutdown.encode();
        b.push(0);
        assert_eq!(
            ToHelper::parse(&b),
            Err(ParseError::WrongSize {
                expected: 16,
                got: 17
            })
        );
    }

    #[test]
    fn every_reserved_byte_must_be_zero() {
        // Header reserved, then each body's reserved and unused bytes.
        let cases: Vec<(Vec<u8>, Vec<usize>)> = vec![
            (
                frame_bytes(),
                (12..16).chain(44..48).chain(56..80).collect(),
            ),
            (
                ToHelper::Hello {
                    min_version: 1,
                    max_version: 1,
                }
                .encode(),
                (12..16).chain(20..24).collect(),
            ),
            (
                ToHelper::SetSize {
                    serial: 0,
                    size: Size::default(),
                }
                .encode(),
                (28..32).collect(),
            ),
            (
                ToHelper::Formats(
                    FormatList::new(
                        1,
                        vec![FormatPair {
                            fourcc: 1,
                            modifier: 1,
                        }],
                    )
                    .unwrap(),
                )
                .encode(),
                (28..32).chain(36..40).chain(48..FORMATS_LEN).collect(),
            ),
            (
                ToHelper::FrameReleased {
                    slot: 0,
                    sequence: 0,
                }
                .encode(),
                (20..24).collect(),
            ),
            (
                ToHelper::FramePresented {
                    serial: 0,
                    slot: 0,
                    sequence: 0,
                    fate: Fate::Presented { time_ns: 0 },
                }
                .encode(),
                (40..44).collect(),
            ),
            // Only a presented frame has a time.
            (
                ToHelper::FramePresented {
                    serial: 0,
                    slot: 0,
                    sequence: 0,
                    fate: Fate::Discarded,
                }
                .encode(),
                (32..44).collect(),
            ),
            (
                ToHelper::FramePresented {
                    serial: 0,
                    slot: 0,
                    sequence: 0,
                    fate: Fate::NotShown,
                }
                .encode(),
                (32..44).collect(),
            ),
            (ToTeno::PoolReset { serial: 0 }.encode(), (20..24).collect()),
            (
                ToTeno::Hello {
                    version: 1,
                    pool_slots: 1,
                }
                .encode(),
                (18..20).collect(),
            ),
        ];
        for (good, offsets) in cases {
            for at in offsets {
                let mut b = good.clone();
                b[at] = 0x80;
                // Helper-to-Teno kinds are 0x01xx.
                let got = if b[7] == 0x01 {
                    ToTeno::parse(&b).map(|_| ())
                } else {
                    ToHelper::parse(&b).map(|_| ())
                };
                assert_eq!(got, Err(ParseError::NonZero(at)), "offset {at}");
            }
        }
    }

    #[test]
    fn bad_version_range() {
        for (min, max) in [(0, 1), (2, 1), (0, 0)] {
            let b = ToHelper::Hello {
                min_version: min,
                max_version: max,
            }
            .encode();
            assert_eq!(
                ToHelper::parse(&b),
                Err(ParseError::BadVersionRange { min, max })
            );
        }
    }

    #[test]
    fn bad_version_and_pool_slots() {
        let b = ToTeno::Hello {
            version: 0,
            pool_slots: 4,
        }
        .encode();
        assert_eq!(ToTeno::parse(&b), Err(ParseError::BadVersion(0)));
        for slots in [0, MAX_SLOTS + 1, u32::MAX] {
            let b = ToTeno::Hello {
                version: 1,
                pool_slots: slots,
            }
            .encode();
            assert_eq!(ToTeno::parse(&b), Err(ParseError::PoolSlots(slots)));
        }
        for slots in 1..=MAX_SLOTS {
            let m = ToTeno::Hello {
                version: 1,
                pool_slots: slots,
            };
            assert_eq!(ToTeno::parse(&m.encode()), Ok(m));
        }
    }

    #[test]
    fn unknown_fate() {
        for code in [0u32, 4, u32::MAX] {
            let mut b = ToHelper::FramePresented {
                serial: 1,
                slot: 0,
                sequence: 1,
                fate: Fate::NotShown,
            }
            .encode();
            b[20..24].copy_from_slice(&code.to_le_bytes());
            assert_eq!(ToHelper::parse(&b), Err(ParseError::UnknownFate(code)));
        }
    }

    #[test]
    fn plane_count() {
        for n in [0, 5, u32::MAX] {
            let mut f = frame();
            f.n_planes = n;
            let b = ToTeno::FrameReady(f).encode();
            assert_eq!(ToTeno::parse(&b), Err(ParseError::PlaneCount(n)));
        }
    }

    #[test]
    fn format_count() {
        let mut b = ToHelper::Formats(FormatList::new(1, Vec::new()).unwrap()).encode();
        b[24..28].copy_from_slice(&129u32.to_le_bytes());
        assert_eq!(ToHelper::parse(&b), Err(ParseError::FormatCount(129)));
        b[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(ToHelper::parse(&b), Err(ParseError::FormatCount(u32::MAX)));
        assert_eq!(
            FormatList::new(
                1,
                vec![
                    FormatPair {
                        fourcc: 0,
                        modifier: 0
                    };
                    MAX_FORMATS + 1
                ]
            ),
            Err(TooManyFormats(MAX_FORMATS + 1))
        );
    }

    #[test]
    fn unknown_error_code() {
        let mut b = ToTeno::Error {
            code: ErrorCode::Internal,
            detail: 0,
        }
        .encode();
        for code in [0u32, 6, u32::MAX] {
            b[16..20].copy_from_slice(&code.to_le_bytes());
            assert_eq!(ToTeno::parse(&b), Err(ParseError::UnknownErrorCode(code)));
        }
    }

    #[test]
    fn version_choice() {
        assert_eq!(choose_version(2, 2), Some(2));
        assert_eq!(choose_version(1, 9), Some(2));
        assert_eq!(choose_version(0, 5), Some(2));
        // Version 1 is no longer spoken.
        assert_eq!(choose_version(1, 1), None);
        assert_eq!(choose_version(3, 9), None);
        assert_eq!(choose_version(0, 0), None);
    }

    #[test]
    fn errors_say_what_went_wrong() {
        let e = ParseError::UnknownKind(0x0105).to_string();
        assert!(e.contains("UnknownKind(261)"), "{e}");
        let e = TooManyFormats(200).to_string();
        assert!(e.contains("200") && e.contains("128"), "{e}");
    }

    #[test]
    fn fd_counts() {
        assert_eq!(ToTeno::FrameReady(frame()).fd_count(), 1);
        for m in all_to_teno()
            .into_iter()
            .filter(|m| !matches!(m, ToTeno::FrameReady(_)))
        {
            assert_eq!(m.fd_count(), 0, "{m:?}");
        }
    }
}
