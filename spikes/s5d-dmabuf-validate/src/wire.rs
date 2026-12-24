// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper's "new buffer" message: fixed size, versioned, little-endian.
//!
//! The message travels as the data part of one `sendmsg` on a
//! `SOCK_SEQPACKET` socketpair; the plane fds travel in the same
//! message as `SCM_RIGHTS`, one fd per plane, in plane order.
//!
//! ```text
//! offset size field
//!      0    4 magic       b"TNFB"
//!      4    2 version     1
//!      6    2 length      80 (the whole message, this header included)
//!      8    4 slot        pool slot the buffer belongs to
//!     12    4 width       pixels
//!     16    4 height      pixels
//!     20    4 fourcc      DRM_FORMAT_* code
//!     24    8 modifier    DRM_FORMAT_MOD_* (one for every plane)
//!     32    4 n_planes    1..=4
//!     36    4 flags       must be 0 (Teno chooses the protocol flags)
//!     40   32 planes[4]   { offset u32, stride u32 }; unused ones all zero
//!     72    8 reserved    must be 0
//! ```
//!
//! Every byte has exactly one meaning: unknown versions, a wrong length,
//! non-zero flags, non-zero reserved bytes and non-zero unused plane
//! entries are all errors, so a future version cannot be misread as this
//! one, and the parser never has to guess.

/// Magic bytes at the start of every message.
pub const MAGIC: [u8; 4] = *b"TNFB";
/// The only version this parser accepts.
pub const VERSION: u16 = 1;
/// Exact size of a version 1 message.
pub const LEN: usize = 80;
/// Most planes any DRM format has, and smithay's `MAX_PLANES`.
pub const MAX_PLANES: usize = 4;

/// One plane as the helper describes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WirePlane {
    pub offset: u32,
    pub stride: u32,
}

/// A parsed message. Parsing only checks the encoding; whether the
/// values are acceptable is `validate`'s job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameMsg {
    pub slot: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    /// 1..=MAX_PLANES; entries past it are zero.
    pub n_planes: u32,
    pub planes: [WirePlane; MAX_PLANES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    WrongSize(usize),
    BadMagic,
    UnsupportedVersion(u16),
    BadLengthField(u16),
    NonZeroFlags(u32),
    NonZeroReserved,
    PlaneCount(u32),
    UnusedPlaneNotZero(usize),
}

fn u16_at(b: &[u8; LEN], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8; LEN], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8; LEN], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

/// Parses one message. `bytes` is exactly what `recvmsg` returned; a
/// short or long read is an error (with `SOCK_SEQPACKET` a longer
/// message is truncated and flagged `MSG_TRUNC`, which the caller must
/// also treat as an error).
pub fn parse(bytes: &[u8]) -> Result<FrameMsg, ParseError> {
    let b: &[u8; LEN] = bytes
        .try_into()
        .map_err(|_| ParseError::WrongSize(bytes.len()))?;
    if b[0..4] != MAGIC {
        return Err(ParseError::BadMagic);
    }
    let version = u16_at(b, 4);
    if version != VERSION {
        return Err(ParseError::UnsupportedVersion(version));
    }
    let length = u16_at(b, 6);
    if usize::from(length) != LEN {
        return Err(ParseError::BadLengthField(length));
    }
    let flags = u32_at(b, 36);
    if flags != 0 {
        return Err(ParseError::NonZeroFlags(flags));
    }
    if b[72..80].iter().any(|&x| x != 0) {
        return Err(ParseError::NonZeroReserved);
    }
    let n_planes = u32_at(b, 32);
    if n_planes == 0 || n_planes as usize > MAX_PLANES {
        return Err(ParseError::PlaneCount(n_planes));
    }
    let mut planes = [WirePlane::default(); MAX_PLANES];
    for (i, p) in planes.iter_mut().enumerate() {
        let at = 40 + i * 8;
        *p = WirePlane {
            offset: u32_at(b, at),
            stride: u32_at(b, at + 4),
        };
        if i >= n_planes as usize && *p != WirePlane::default() {
            return Err(ParseError::UnusedPlaneNotZero(i));
        }
    }
    Ok(FrameMsg {
        slot: u32_at(b, 8),
        width: u32_at(b, 12),
        height: u32_at(b, 16),
        fourcc: u32_at(b, 20),
        modifier: u64_at(b, 24),
        n_planes,
        planes,
    })
}

/// The helper's side, and the tests'. Unused planes are written as zero
/// whatever `msg.planes` holds past `n_planes`.
pub fn encode(msg: &FrameMsg) -> [u8; LEN] {
    let mut b = [0u8; LEN];
    b[0..4].copy_from_slice(&MAGIC);
    b[4..6].copy_from_slice(&VERSION.to_le_bytes());
    b[6..8].copy_from_slice(&(LEN as u16).to_le_bytes());
    b[8..12].copy_from_slice(&msg.slot.to_le_bytes());
    b[12..16].copy_from_slice(&msg.width.to_le_bytes());
    b[16..20].copy_from_slice(&msg.height.to_le_bytes());
    b[20..24].copy_from_slice(&msg.fourcc.to_le_bytes());
    b[24..32].copy_from_slice(&msg.modifier.to_le_bytes());
    b[32..36].copy_from_slice(&msg.n_planes.to_le_bytes());
    let used = (msg.n_planes as usize).min(MAX_PLANES);
    for (i, p) in msg.planes.iter().take(used).enumerate() {
        let at = 40 + i * 8;
        b[at..at + 4].copy_from_slice(&p.offset.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&p.stride.to_le_bytes());
    }
    b
}
