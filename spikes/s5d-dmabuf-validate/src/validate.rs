// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The pure validator: given a parsed helper message, the facts about
//! the fds that came with it, the compositor's dmabuf feedback and
//! Teno's own policy, it either returns a `ValidBuffer` or a reason.
//!
//! The goal is that nothing it accepts can make a `linux-dmabuf-v1`
//! request raise a protocol error: every precondition the protocol (and
//! smithay's implementation of it, which niri uses) checks is checked
//! here first, more strictly. What the validator cannot check (buffer
//! content, the driver's own import rules) can still make the import
//! fail, which is why the importer must use `create` and handle
//! `failed`, never `create_immed` (see docs/spikes/s5d.md).
//!
//! No I/O: the fd facts are gathered by the caller (fstat, fstatfs,
//! lseek) and passed in.

use crate::wire::{FrameMsg, MAX_PLANES};

/// fstatfs `f_type` of a dma-buf fd (`DMA_BUF_MAGIC`, linux/magic.h).
pub const DMA_BUF_MAGIC: u64 = 0x444d_4142;

/// `DRM_FORMAT_MOD_INVALID`: "implicit modifier"; never accepted.
pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
pub const MOD_LINEAR: u64 = 0;
pub const I915_X_TILED: u64 = 0x0100_0000_0000_0001;
pub const I915_Y_TILED: u64 = 0x0100_0000_0000_0002;
pub const I915_4_TILED: u64 = 0x0100_0000_0000_0009;
const VENDOR_NVIDIA: u64 = 0x03;

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

pub const AB24: u32 = fourcc(b"AB24");
pub const XB24: u32 = fourcc(b"XB24");
pub const AR24: u32 = fourcc(b"AR24");
pub const XR24: u32 = fourcc(b"XR24");
pub const AB30: u32 = fourcc(b"AB30");
pub const XB30: u32 = fourcc(b"XB30");
pub const AR30: u32 = fourcc(b"AR30");
pub const XR30: u32 = fourcc(b"XR30");

/// Formats Teno accepts: single plane, 4 bytes per pixel. That is all
/// the helper renders (S5a: `AB24`, `AB30`).
pub const FORMATS: [u32; 8] = [AB24, XB24, AR24, XR24, AB30, XB30, AR30, XR30];
const BYTES_PER_PIXEL: u64 = 4;
const PLANES_PER_FORMAT: u32 = 1;

/// The memory footprint rules of one accepted modifier: the layout's
/// tile height (rows are padded up to it), the stride alignment it
/// needs, and whether a non-zero offset is allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub row_align: u32,
    pub stride_align: u32,
    pub offset_allowed: bool,
}

/// The modifier allow-list. Anything not described here is rejected,
/// even when the compositor advertises it: compressed Intel layouts
/// with aux planes (CCS), AMD layouts, and future ones. They are not
/// what the helper produces on the target machines, and their true
/// footprint is not computed here.
pub fn layout(modifier: u64) -> Option<Layout> {
    match modifier {
        MOD_LINEAR => Some(Layout {
            row_align: 1,
            stride_align: 4,
            offset_allowed: true,
        }),
        // 512 B x 8 rows tiles.
        I915_X_TILED => Some(Layout {
            row_align: 8,
            stride_align: 512,
            offset_allowed: false,
        }),
        // 128 B x 32 rows tiles.
        I915_Y_TILED | I915_4_TILED => Some(Layout {
            row_align: 32,
            stride_align: 128,
            offset_allowed: false,
        }),
        m if m >> 56 == VENDOR_NVIDIA => nvidia_block_linear(m),
        _ => None,
    }
}

/// `DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D(c, s, g, k, h)` with 8-row
/// GOBs (g = 0 or 2), block height 2^h GOBs (h <= 5), reserved bits
/// zero. GOBs are 64 bytes wide, so the stride is a multiple of 64 and
/// the rows are padded to a whole block: 8 << h rows.
fn nvidia_block_linear(m: u64) -> Option<Layout> {
    let h = (m & 0xf) as u32;
    let g = (m >> 20) & 0x3;
    let reserved_9_11 = (m >> 9) & 0x7;
    let reserved_28_55 = (m >> 28) & 0x0fff_ffff;
    let bit4 = (m >> 4) & 1;
    let bits_5_8 = (m >> 5) & 0xf;
    if bit4 != 1 || bits_5_8 != 0 || reserved_9_11 != 0 || reserved_28_55 != 0 {
        return None;
    }
    if h > 5 || !(g == 0 || g == 2) {
        return None;
    }
    Some(Layout {
        row_align: 8 << h,
        stride_align: 64,
        offset_allowed: false,
    })
}

/// What Teno learned about one received fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FdFacts {
    /// `st_mode & S_IFMT` from fstat.
    pub file_type: u32,
    /// `f_type` from fstatfs.
    pub fs_magic: u64,
    /// `lseek(fd, 0, SEEK_END)`, `None` if it failed.
    pub seek_end: Option<u64>,
}

/// One `zwp_linux_dmabuf_feedback_v1` tranche, its format table indices
/// already resolved to pairs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tranche {
    pub target_device: u64,
    pub flags: u32,
    pub pairs: Vec<(u32, u64)>,
}

/// The compositor's default feedback, as received on Teno's connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feedback {
    /// Version of the bound `zwp_linux_dmabuf_v1`. Below 4 there is no
    /// feedback and no promise that unadvertised pairs are rejected the
    /// same way, so Teno refuses to import at all.
    pub interface_version: u32,
    pub main_device: u64,
    pub tranches: Vec<Tranche>,
}

impl Feedback {
    /// Pairs the compositor can import on its main device.
    pub fn supports(&self, fourcc: u32, modifier: u64) -> bool {
        self.tranches
            .iter()
            .filter(|t| t.target_device == self.main_device)
            .any(|t| t.pairs.contains(&(fourcc, modifier)))
    }
}

/// Teno's own limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub max_width: u32,
    pub max_height: u32,
    pub pool_slots: u32,
    /// The size Teno asked the helper to render at. The subsurface's
    /// viewport source and destination are derived from it, so a buffer
    /// of another size could make *those* requests fail (wp_viewport
    /// `out_of_buffer`), not only the dmabuf ones.
    pub expected_size: Option<(u32, u32)>,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            max_width: 8192,
            max_height: 8192,
            pool_slots: 4,
            expected_size: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// The interface is older than v4 (no feedback).
    OldInterface(u32),
    /// `MSG_CTRUNC` was set: some fds were dropped by the kernel.
    FdsTruncated,
    /// Not exactly one fd per plane.
    FdCount {
        planes: u32,
        fds: usize,
    },
    SlotOutOfRange(u32),
    FormatNotAllowed(u32),
    PlaneCountForFormat {
        format: u32,
        planes: u32,
    },
    ModifierNotAllowed(u64),
    NotAdvertised {
        format: u32,
        modifier: u64,
    },
    Dimensions {
        width: u32,
        height: u32,
    },
    UnexpectedSize {
        width: u32,
        height: u32,
    },
    NotDmabuf {
        plane: usize,
    },
    NoSize {
        plane: usize,
    },
    StrideTooSmall {
        plane: usize,
    },
    StrideAlignment {
        plane: usize,
    },
    OffsetNotAllowed {
        plane: usize,
    },
    OffsetAlignment {
        plane: usize,
    },
    /// offset + stride * height must fit in a u32: smithay computes it
    /// in u32 and raises `out_of_bounds` on overflow.
    U32Overflow {
        plane: usize,
    },
    /// The layout's footprint (rows padded to the tile height) does not
    /// fit in the dmabuf.
    OutOfBounds {
        plane: usize,
    },
}

/// One plane, ready for `zwp_linux_buffer_params_v1.add`. The plane
/// index is the position in `ValidBuffer::planes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidPlane {
    /// Index into the received fds.
    pub fd_index: usize,
    pub offset: u32,
    pub stride: u32,
}

/// Arguments for exactly one params object: `add` for every plane in
/// order, then `create` once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidBuffer {
    pub slot: u32,
    pub width: i32,
    pub height: i32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<ValidPlane>,
}

fn round_up(v: u64, align: u64) -> u64 {
    v.div_ceil(align) * align
}

/// Validates one "new buffer" message. `fds` are the fds that came with
/// it, in order; `fds_truncated` is `MSG_CTRUNC`.
pub fn validate(
    msg: &FrameMsg,
    fds: &[FdFacts],
    fds_truncated: bool,
    feedback: &Feedback,
    policy: &Policy,
) -> Result<ValidBuffer, Reject> {
    if feedback.interface_version < 4 {
        return Err(Reject::OldInterface(feedback.interface_version));
    }
    if fds_truncated {
        return Err(Reject::FdsTruncated);
    }
    let n = msg.n_planes;
    if n == 0 || n as usize > MAX_PLANES || fds.len() != n as usize {
        return Err(Reject::FdCount {
            planes: n,
            fds: fds.len(),
        });
    }
    if msg.slot >= policy.pool_slots {
        return Err(Reject::SlotOutOfRange(msg.slot));
    }
    if !FORMATS.contains(&msg.fourcc) {
        return Err(Reject::FormatNotAllowed(msg.fourcc));
    }
    if n != PLANES_PER_FORMAT {
        return Err(Reject::PlaneCountForFormat {
            format: msg.fourcc,
            planes: n,
        });
    }
    let Some(layout) = layout(msg.modifier) else {
        return Err(Reject::ModifierNotAllowed(msg.modifier));
    };
    if !feedback.supports(msg.fourcc, msg.modifier) {
        return Err(Reject::NotAdvertised {
            format: msg.fourcc,
            modifier: msg.modifier,
        });
    }
    let (w, h) = (msg.width, msg.height);
    // The caps also keep both well inside i32 (the protocol's type).
    let cap_w = policy.max_width.min(i32::MAX as u32);
    let cap_h = policy.max_height.min(i32::MAX as u32);
    if w == 0 || h == 0 || w > cap_w || h > cap_h {
        return Err(Reject::Dimensions {
            width: w,
            height: h,
        });
    }
    if let Some((ew, eh)) = policy.expected_size
        && (ew, eh) != (w, h)
    {
        return Err(Reject::UnexpectedSize {
            width: w,
            height: h,
        });
    }

    let mut planes = Vec::with_capacity(n as usize);
    for (i, (p, fd)) in msg.planes.iter().zip(fds).take(n as usize).enumerate() {
        if fd.fs_magic != DMA_BUF_MAGIC {
            return Err(Reject::NotDmabuf { plane: i });
        }
        let Some(size) = fd.seek_end else {
            return Err(Reject::NoSize { plane: i });
        };
        let (offset, stride) = (u64::from(p.offset), u64::from(p.stride));
        // Only plane 0 exists for the accepted formats, so its width is
        // the buffer's.
        if stride < u64::from(w) * BYTES_PER_PIXEL {
            return Err(Reject::StrideTooSmall { plane: i });
        }
        if p.stride % layout.stride_align != 0 {
            return Err(Reject::StrideAlignment { plane: i });
        }
        if !layout.offset_allowed && p.offset != 0 {
            return Err(Reject::OffsetNotAllowed { plane: i });
        }
        if p.offset % 4 != 0 {
            return Err(Reject::OffsetAlignment { plane: i });
        }
        // u64 cannot overflow here: both factors are below 2^32.
        if offset + stride * u64::from(h) > u64::from(u32::MAX) {
            return Err(Reject::U32Overflow { plane: i });
        }
        let rows = round_up(u64::from(h), u64::from(layout.row_align));
        if offset + stride * rows > size {
            return Err(Reject::OutOfBounds { plane: i });
        }
        planes.push(ValidPlane {
            fd_index: i,
            offset: p.offset,
            stride: p.stride,
        });
    }
    Ok(ValidBuffer {
        slot: msg.slot,
        width: w as i32,
        height: h as i32,
        fourcc: msg.fourcc,
        modifier: msg.modifier,
        planes,
    })
}
