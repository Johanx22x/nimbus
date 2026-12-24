// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The validator: whether a frame from the helper may reach the
//! compositor.
//!
//! Nimbus imports the helper's dmabufs with `linux-dmabuf-v1` on GPUI's
//! own Wayland connection, where a bad parameter can be a fatal protocol
//! error that ends the connection, and Nimbus with it. [`validate`] takes
//! the parsed [`FrameReady`], facts Nimbus gathered about each fd itself
//! ([`FdFacts`]: the filesystem magic, the size from `lseek(SEEK_END)`,
//! the exporter and the file's identity), the compositor's [`Feedback`]
//! and the [`Request`]
//! Nimbus made, and accepts only what every check in the protocol and in
//! smithay (niri's implementation) lets through, more strictly where the
//! two differ. The rules, in order, as S5d measured them
//! (docs/spikes/s5d.md):
//!
//! 1. The bound `zwp_linux_dmabuf_v1` is v4 or later.
//! 2. No `MSG_CTRUNC`, and exactly one fd per plane.
//! 3. The slot is inside the pool.
//! 4. The format is on [`FORMATS`] (one plane, 4 bytes a pixel) and the
//!    frame has one plane.
//! 5. The modifier is on the allow-list ([`layout`]), which also fixes
//!    its padded footprint.
//! 6. The pair is advertised in a tranche of the main device.
//! 7. The size is 1..=[`MAX_DIMENSION`] each way and the one Nimbus asked
//!    for.
//! 8. For each plane: a dmabuf exported by the driver of the
//!    compositor's main device ([`exporter_for_driver`]), with a known
//!    size and identity; the stride covers a row and is aligned for the
//!    layout, the offset is allowed and aligned, `offset + stride *
//!    height` fits a `u32` (smithay's arithmetic), and `offset + stride *
//!    padded rows` fits the buffer.
//!
//! The exporter rule is the second layer against the S5d incident, in
//! which buffers from another GPU and udmabufs were followed by the
//! compositor aborting in that GPU's driver. The first layer is the
//! sandbox, which gives the helper only the main device's render node
//! (ADR 0031, ADR 0032).
//!
//! What the validator cannot see can still make the import fail: the
//! driver's own rules, a feedback that changed. So the importer must use
//! `create` and handle `failed`, and **never `create_immed`**, which
//! turns every import failure into the fatal `invalid_wl_buffer`. What
//! is accepted can still be drawn wrong (a misdescribed but in-bounds
//! buffer shows garbage); that is the helper's own rectangle.
//!
//! No I/O: the caller gathers the facts ([`crate::channel::fd_facts`]).

use std::time::Duration;

use crate::wire::{
    FormatList, FormatPair, FrameReady, MAX_FORMATS, MAX_PLANES, MAX_SLOTS, Plane, Size,
};

/// fstatfs `f_type` of a dmabuf fd (`DMA_BUF_MAGIC`, linux/magic.h).
pub const DMA_BUF_MAGIC: u64 = 0x444d_4142;

/// `DRM_FORMAT_MOD_INVALID`, the "implicit modifier": never accepted.
pub const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// `DRM_FORMAT_MOD_LINEAR`.
pub const MOD_LINEAR: u64 = 0;
/// `I915_FORMAT_MOD_X_TILED`.
pub const I915_X_TILED: u64 = 0x0100_0000_0000_0001;
/// `I915_FORMAT_MOD_Y_TILED`.
pub const I915_Y_TILED: u64 = 0x0100_0000_0000_0002;
/// `I915_FORMAT_MOD_4_TILED`.
pub const I915_4_TILED: u64 = 0x0100_0000_0000_0009;
const VENDOR_NVIDIA: u64 = 0x03;

/// The dmabuf exporter name (`exp_name` in `/proc/self/fdinfo`) of the
/// buffers a GPU driver exports, from the name of the kernel driver
/// bound to the device (`/sys/dev/char/<major>:<minor>/device/driver`).
/// `None` for a driver not measured yet: frames are then refused, and
/// Nimbus falls back to the separate-window player.
///
/// Measured on 2026-12-23, kernel 7.3.8:
/// - `nvidia` (620.85.02): GBM buffers on its render node say `drm`, the
///   name of the DRM core's generic PRIME export, which other drivers
///   using it (nouveau, virtio-gpu, vgem…) share. So on an NVIDIA main
///   device this rule only refuses buffers of drivers with their own
///   exporter (i915, udmabuf); the sandbox's device rule does the rest.
/// - `i915`: `i915` (S5d).
///
/// A udmabuf (`udmabuf`) is never the main device's export, so it is
/// always refused: the helper renders on the GPU and has no use for
/// one, and udmabufs were among the buffers of the S5d incident.
#[must_use]
pub fn exporter_for_driver(driver: &str) -> Option<&'static str> {
    match driver {
        "nvidia" => Some("drm"),
        "i915" => Some("i915"),
        _ => None,
    }
}

/// The largest width or height accepted. Both then fit the protocol's
/// `i32`, and `stride * height` stays far below `u64::MAX`.
pub const MAX_DIMENSION: u32 = 8192;

const fn fourcc(s: [u8; 4]) -> u32 {
    u32::from_le_bytes(s)
}

/// `DRM_FORMAT_ABGR8888`.
pub const AB24: u32 = fourcc(*b"AB24");
/// `DRM_FORMAT_XBGR8888`.
pub const XB24: u32 = fourcc(*b"XB24");
/// `DRM_FORMAT_ARGB8888`.
pub const AR24: u32 = fourcc(*b"AR24");
/// `DRM_FORMAT_XRGB8888`.
pub const XR24: u32 = fourcc(*b"XR24");
/// `DRM_FORMAT_ABGR2101010`.
pub const AB30: u32 = fourcc(*b"AB30");
/// `DRM_FORMAT_XBGR2101010`.
pub const XB30: u32 = fourcc(*b"XB30");
/// `DRM_FORMAT_ARGB2101010`.
pub const AR30: u32 = fourcc(*b"AR30");
/// `DRM_FORMAT_XRGB2101010`.
pub const XR30: u32 = fourcc(*b"XR30");

/// The formats Nimbus accepts: one plane, 4 bytes a pixel. That is all the
/// helper renders (S5a: `AB24` and `AB30`).
pub const FORMATS: [u32; 8] = [AB24, XB24, AR24, XR24, AB30, XB30, AR30, XR30];
const BYTES_PER_PIXEL: u64 = 4;
const PLANES_PER_FORMAT: u32 = 1;

/// The memory footprint of one accepted modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The tile height: rows are padded up to a multiple of it.
    pub row_align: u32,
    /// The stride must be a multiple of this (the tile width in bytes).
    pub stride_align: u32,
    /// Whether a plane may start at a non-zero offset.
    pub offset_allowed: bool,
}

/// The modifier allow-list. Anything not described here is rejected even
/// when the compositor advertises it: `DRM_FORMAT_MOD_INVALID`,
/// compressed Intel layouts with aux planes (CCS), AMD layouts and any
/// future ones. They are not what the helper produces on the target
/// machines, and their true footprint is not computed here.
#[must_use]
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
/// GOBs (g = 0 or 2), block height 2^h GOBs with h <= 5, and the
/// reserved bits zero. GOBs are 64 bytes wide, so the stride is a
/// multiple of 64, and rows are padded to a whole block: 8 << h rows.
fn nvidia_block_linear(m: u64) -> Option<Layout> {
    let h = m & 0xf;
    let bit4 = (m >> 4) & 1;
    let bits_5_8 = (m >> 5) & 0xf;
    let bits_9_11 = (m >> 9) & 0x7;
    let g = (m >> 20) & 0x3;
    // drm_fourcc.h: bits 55:26 are reserved and must be zero.
    let bits_26_55 = (m >> 26) & 0x3fff_ffff;
    if bit4 != 1 || bits_5_8 != 0 || bits_9_11 != 0 || bits_26_55 != 0 {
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

/// The identity of an open file: `st_dev` and `st_ino` from `fstat`.
/// A dmabuf keeps its identity for its whole life, so a slot can be
/// pinned to one buffer ([`crate::Session`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    /// `st_dev`.
    pub dev: u64,
    /// `st_ino`.
    pub ino: u64,
}

/// What Nimbus learned about one received fd, by itself
/// ([`crate::channel::fd_facts`]): never what the helper claims. Only
/// the channel builds these (and tests, with the `testing` feature).
///
/// For an fd whose `/proc/self/fd` link does not name a dmabuf, nothing
/// else is asked (an fd on FUSE or a network file system could block
/// `fstatfs`), and every fact is empty: magic 0, no size, no exporter,
/// no identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FdFacts {
    fs_magic: u64,
    size: Option<u64>,
    exporter: Option<String>,
    id: Option<FileId>,
}

impl FdFacts {
    // Only the channel gathers facts, and it is Unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn new(
        fs_magic: u64,
        size: Option<u64>,
        exporter: Option<String>,
        id: Option<FileId>,
    ) -> FdFacts {
        FdFacts {
            fs_magic,
            size,
            exporter,
            id,
        }
    }

    /// The facts of an fd that is not a dmabuf.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn not_dmabuf() -> FdFacts {
        FdFacts::new(0, None, None, None)
    }

    /// Facts as a test wants them.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn for_tests(
        fs_magic: u64,
        size: Option<u64>,
        exporter: Option<&str>,
        id: Option<FileId>,
    ) -> FdFacts {
        FdFacts::new(fs_magic, size, exporter.map(str::to_owned), id)
    }

    /// `f_type` from `fstatfs`; 0 when not asked or it failed.
    #[must_use]
    pub fn fs_magic(&self) -> u64 {
        self.fs_magic
    }

    /// `lseek(fd, 0, SEEK_END)`; `None` when not asked or it failed.
    #[must_use]
    pub fn size(&self) -> Option<u64> {
        self.size
    }

    /// `exp_name` from `/proc/self/fdinfo`.
    #[must_use]
    pub fn exporter(&self) -> Option<&str> {
        self.exporter.as_deref()
    }

    /// The file's identity, from `fstat`.
    #[must_use]
    pub fn id(&self) -> Option<FileId> {
        self.id
    }
}

/// One received fd and its facts. `F` is the fd itself (`OwnedFd` in
/// Nimbus; anything in tests): the validator never looks at it, it only
/// hands it on inside the [`ValidatedFrame`], so the fd imported is the
/// fd checked. Only the channel builds these (and tests, with the
/// `testing` feature).
#[derive(Debug, PartialEq, Eq)]
pub struct ReceivedFd<F> {
    fd: F,
    facts: FdFacts,
}

impl<F> ReceivedFd<F> {
    // Only the channel receives fds, and it is Unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn new(fd: F, facts: FdFacts) -> ReceivedFd<F> {
        ReceivedFd { fd, facts }
    }

    /// An fd with the facts a test wants.
    #[cfg(any(test, feature = "testing"))]
    pub fn for_tests(fd: F, facts: FdFacts) -> ReceivedFd<F> {
        ReceivedFd::new(fd, facts)
    }

    /// The fd.
    pub fn fd(&self) -> &F {
        &self.fd
    }

    /// What Nimbus learned about it.
    #[must_use]
    pub fn facts(&self) -> &FdFacts {
        &self.facts
    }
}

/// One `zwp_linux_dmabuf_feedback_v1` tranche, its format table indices
/// already resolved to pairs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tranche {
    /// The tranche's target device (`dev_t`).
    pub target_device: u64,
    /// The pairs of the tranche.
    pub pairs: Vec<FormatPair>,
}

/// The compositor's dmabuf feedback for the video surface, as Nimbus last
/// received it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feedback {
    /// The version of the bound `zwp_linux_dmabuf_v1`. Below 4 there is
    /// no feedback, and no promise that unadvertised pairs fail the same
    /// way, so nothing is imported.
    pub interface_version: u32,
    /// The compositor's main device (`dev_t`).
    pub main_device: u64,
    /// The exporter name of the main device's buffers, from its driver
    /// ([`crate::channel::main_exporter`]); `None` for a driver not
    /// measured yet, and then no frame is accepted.
    pub main_exporter: Option<String>,
    /// The tranches, in the compositor's order of preference.
    pub tranches: Vec<Tranche>,
}

impl Feedback {
    /// Whether the compositor can import this pair on its main device.
    #[must_use]
    pub fn supports(&self, pair: FormatPair) -> bool {
        self.tranches
            .iter()
            .filter(|t| t.target_device == self.main_device)
            .any(|t| t.pairs.contains(&pair))
    }
}

impl FormatList {
    /// What to tell the helper it may allocate in: the main device's
    /// pairs, in the compositor's order, that are also on Nimbus's
    /// allow-list, without repeats and at most [`MAX_FORMATS`] of them.
    /// Exactly the pairs [`validate`] accepts.
    #[must_use]
    pub fn from_feedback(feedback: &Feedback) -> FormatList {
        let mut pairs: Vec<FormatPair> = Vec::new();
        let main = feedback
            .tranches
            .iter()
            .filter(|t| t.target_device == feedback.main_device);
        for &pair in main.flat_map(|t| &t.pairs) {
            if pairs.len() == MAX_FORMATS {
                break;
            }
            if FORMATS.contains(&pair.fourcc)
                && layout(pair.modifier).is_some()
                && !pairs.contains(&pair)
            {
                pairs.push(pair);
            }
        }
        FormatList {
            main_device: feedback.main_device,
            pairs,
        }
    }
}

/// What Nimbus asked the helper for, which the frame must match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// The size of the last [`ToHelper::SetSize`](crate::ToHelper) the
    /// helper acknowledged with a pool reset. The subsurface's viewport
    /// is derived from it, so a buffer of another size could make those
    /// requests fatal too (`wp_viewport.out_of_buffer`).
    pub size: Size,
    /// The pool size from the helper's hello, at most [`MAX_SLOTS`].
    pub pool_slots: u32,
    /// The serial of that size request: the generation every frame
    /// validated now belongs to ([`ValidatedFrame::serial`]).
    pub serial: u32,
}

/// Why a frame was not accepted. The frame is dropped (its fds closed);
/// Nimbus tells the helper the slot is free and counts the failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// The bound interface is older than v4 (no feedback).
    OldInterface(u32),
    /// `MSG_CTRUNC` was set: the kernel dropped some fds.
    FdsTruncated,
    /// Not exactly one fd per plane.
    FdCount {
        /// Planes in the message.
        planes: u32,
        /// Fds that came with it.
        fds: usize,
    },
    /// The slot is outside the pool.
    SlotOutOfRange(u32),
    /// The format is not on [`FORMATS`].
    FormatNotAllowed(u32),
    /// The format has one plane, the frame another number.
    PlaneCountForFormat {
        /// The frame's format.
        format: u32,
        /// The frame's planes.
        planes: u32,
    },
    /// The modifier is not on the allow-list ([`layout`]).
    ModifierNotAllowed(u64),
    /// The compositor did not advertise the pair on its main device.
    NotAdvertised(FormatPair),
    /// A width or height of 0 or above [`MAX_DIMENSION`].
    Dimensions(Size),
    /// Not the size Nimbus asked for.
    UnexpectedSize(Size),
    /// The fd is not a dmabuf.
    NotDmabuf {
        /// The plane.
        plane: usize,
    },
    /// The main device's exporter is unknown ([`exporter_for_driver`]).
    UnknownMainExporter,
    /// The dmabuf was exported by another driver than the main device's.
    ForeignExporter {
        /// The plane.
        plane: usize,
    },
    /// The fd's identity is unknown.
    NoIdentity {
        /// The plane.
        plane: usize,
    },
    /// The compositor still holds this slot's buffer ([`crate::Session`]).
    SlotHeld(u32),
    /// The sequence is not above the slot's previous frame's in this
    /// pool ([`crate::Session`]).
    SequenceNotIncreasing(u32),
    /// Not the buffer this slot was pinned to at its first frame since
    /// the pool reset ([`crate::Session`]).
    BufferChanged(u32),
    /// The fd's size is unknown.
    NoSize {
        /// The plane.
        plane: usize,
    },
    /// The stride is less than a row of pixels.
    StrideTooSmall {
        /// The plane.
        plane: usize,
    },
    /// The stride is not a multiple of the layout's tile width.
    StrideAlignment {
        /// The plane.
        plane: usize,
    },
    /// A non-zero offset on a tiled layout.
    OffsetNotAllowed {
        /// The plane.
        plane: usize,
    },
    /// An offset that is not a whole pixel.
    OffsetAlignment {
        /// The plane.
        plane: usize,
    },
    /// `offset + stride * height` does not fit a `u32`: smithay computes
    /// it in `u32` and raises `out_of_bounds` on overflow.
    U32Overflow {
        /// The plane.
        plane: usize,
    },
    /// The layout's footprint, rows padded to the tile height, does not
    /// fit in the dmabuf.
    OutOfBounds {
        /// The plane.
        plane: usize,
    },
}

/// One plane of a [`ValidatedFrame`], for
/// `zwp_linux_buffer_params_v1.add`. Its plane index is its position in
/// [`ValidatedFrame::planes`].
#[derive(Debug, PartialEq, Eq)]
pub struct ValidPlane<F> {
    fd: F,
    id: FileId,
    offset: u32,
    stride: u32,
}

impl<F> ValidPlane<F> {
    /// The plane's fd.
    pub fn fd(&self) -> &F {
        &self.fd
    }

    /// The identity of the plane's dmabuf.
    #[must_use]
    pub fn id(&self) -> FileId {
        self.id
    }

    /// The plane's byte offset.
    #[must_use]
    pub fn offset(&self) -> u32 {
        self.offset
    }

    /// The plane's stride.
    #[must_use]
    pub fn stride(&self) -> u32 {
        self.stride
    }
}

/// A frame that passed [`validate`]: the arguments for exactly one
/// params object (`add` for each plane in order, then `create` once,
/// never `create_immed`).
///
/// Its fields are private and [`validate`] is its only constructor, so
/// an importer that takes a `ValidatedFrame` cannot be given a frame
/// that skipped the checks. It owns the fds that were checked; the
/// importer consumes it, so one frame makes one params object.
#[derive(Debug, PartialEq, Eq)]
pub struct ValidatedFrame<F> {
    serial: u32,
    slot: u32,
    width: i32,
    height: i32,
    fourcc: u32,
    modifier: u64,
    planes: Vec<ValidPlane<F>>,
    pts_ns: u64,
    duration_ns: u64,
    sequence: u64,
}

impl<F> ValidatedFrame<F> {
    /// The frame's sequence in its pool ([`FrameReady::sequence`]),
    /// to echo in [`crate::ToHelper::FrameReleased`].
    #[must_use]
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The size serial the frame was validated under: a frame whose
    /// serial is no longer the session's is stale and must be dropped
    /// ([`crate::Session::is_current`]).
    #[must_use]
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// The pool slot.
    #[must_use]
    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// The width, as the protocol's `i32`.
    #[must_use]
    pub fn width(&self) -> i32 {
        self.width
    }

    /// The height, as the protocol's `i32`.
    #[must_use]
    pub fn height(&self) -> i32 {
        self.height
    }

    /// The `DRM_FORMAT_*` code.
    #[must_use]
    pub fn fourcc(&self) -> u32 {
        self.fourcc
    }

    /// The modifier.
    #[must_use]
    pub fn modifier(&self) -> u64 {
        self.modifier
    }

    /// The modifier as `add` takes it: high and low 32 bits.
    #[must_use]
    pub fn modifier_hi_lo(&self) -> (u32, u32) {
        let [l0, l1, l2, l3, h0, h1, h2, h3] = self.modifier.to_le_bytes();
        (
            u32::from_le_bytes([h0, h1, h2, h3]),
            u32::from_le_bytes([l0, l1, l2, l3]),
        )
    }

    /// The planes, in plane order.
    #[must_use]
    pub fn planes(&self) -> &[ValidPlane<F>] {
        &self.planes
    }

    /// When to show the frame, in nanoseconds on `CLOCK_MONOTONIC`,
    /// given the time now: the helper's hint ([`FrameReady::pts_ns`])
    /// held to `now_ns..=now_ns + MAX_LEAD_NS`. "As soon as possible"
    /// (0) and times in the past are `now_ns`; a hostile hint can delay
    /// a frame by at most [`MAX_LEAD_NS`].
    #[must_use]
    pub fn present_at(&self, now_ns: u64) -> u64 {
        self.pts_ns
            .clamp(now_ns, now_ns.saturating_add(MAX_LEAD_NS))
    }

    /// How long the frame should stay on screen: the helper's hint
    /// ([`FrameReady::duration_ns`]), or `None` when it is 0 (unknown) or
    /// longer than [`MAX_FRAME_DURATION`].
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        let d = Duration::from_nanos(self.duration_ns);
        (!d.is_zero() && d <= MAX_FRAME_DURATION).then_some(d)
    }

    /// The planes, by value, for the importer.
    #[must_use]
    pub fn into_planes(self) -> Vec<ValidPlane<F>> {
        self.planes
    }
}

/// How far ahead of now a frame may ask to be shown: 1 s.
pub const MAX_LEAD_NS: u64 = 1_000_000_000;

/// The longest frame duration taken from the helper: 10 s.
pub const MAX_FRAME_DURATION: Duration = Duration::from_secs(10);

fn round_up(v: u64, align: u64) -> u64 {
    v.div_ceil(align) * align
}

/// Checks one frame. `fds` are the fds that came with it, in order, with
/// the facts Nimbus gathered; `control_truncated` is `MSG_CTRUNC`.
///
/// # Errors
///
/// The first [`Reject`] reason that applies, in the order of the module
/// docs.
pub fn validate<F>(
    frame: &FrameReady,
    fds: Vec<ReceivedFd<F>>,
    control_truncated: bool,
    feedback: &Feedback,
    request: &Request,
) -> Result<ValidatedFrame<F>, Reject> {
    if feedback.interface_version < 4 {
        return Err(Reject::OldInterface(feedback.interface_version));
    }
    if control_truncated {
        return Err(Reject::FdsTruncated);
    }
    let n = frame.n_planes;
    let n_usize = usize::try_from(n).unwrap_or(usize::MAX);
    if n == 0 || n_usize > MAX_PLANES || fds.len() != n_usize {
        return Err(Reject::FdCount {
            planes: n,
            fds: fds.len(),
        });
    }
    if frame.slot >= request.pool_slots.min(MAX_SLOTS) {
        return Err(Reject::SlotOutOfRange(frame.slot));
    }
    if !FORMATS.contains(&frame.fourcc) {
        return Err(Reject::FormatNotAllowed(frame.fourcc));
    }
    if n != PLANES_PER_FORMAT {
        return Err(Reject::PlaneCountForFormat {
            format: frame.fourcc,
            planes: n,
        });
    }
    let Some(layout) = layout(frame.modifier) else {
        return Err(Reject::ModifierNotAllowed(frame.modifier));
    };
    let pair = FormatPair {
        fourcc: frame.fourcc,
        modifier: frame.modifier,
    };
    if !feedback.supports(pair) {
        return Err(Reject::NotAdvertised(pair));
    }
    let size = frame.size;
    let in_range = |v: u32| (1..=MAX_DIMENSION).contains(&v);
    if !in_range(size.width) || !in_range(size.height) {
        return Err(Reject::Dimensions(size));
    }
    if size != request.size {
        return Err(Reject::UnexpectedSize(size));
    }

    let mut planes = Vec::with_capacity(n_usize);
    let Some(main_exporter) = feedback.main_exporter.as_deref() else {
        return Err(Reject::UnknownMainExporter);
    };
    for (i, (p, fd)) in frame.planes.iter().zip(fds).enumerate() {
        planes.push(check_plane(i, *p, fd, main_exporter, layout, size)?);
    }
    // Both are at most MAX_DIMENSION, checked above.
    let to_i32 = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
    Ok(ValidatedFrame {
        serial: request.serial,
        slot: frame.slot,
        width: to_i32(size.width),
        height: to_i32(size.height),
        fourcc: frame.fourcc,
        modifier: frame.modifier,
        planes,
        pts_ns: frame.pts_ns,
        duration_ns: frame.duration_ns,
        sequence: frame.sequence,
    })
}

/// Rule 8 for plane `i`.
fn check_plane<F>(
    i: usize,
    p: Plane,
    fd: ReceivedFd<F>,
    main_exporter: &str,
    layout: Layout,
    size: Size,
) -> Result<ValidPlane<F>, Reject> {
    let (w, h) = (u64::from(size.width), u64::from(size.height));
    if fd.facts.fs_magic != DMA_BUF_MAGIC {
        return Err(Reject::NotDmabuf { plane: i });
    }
    if fd.facts.exporter() != Some(main_exporter) {
        return Err(Reject::ForeignExporter { plane: i });
    }
    let Some(buffer_size) = fd.facts.size else {
        return Err(Reject::NoSize { plane: i });
    };
    let Some(id) = fd.facts.id else {
        return Err(Reject::NoIdentity { plane: i });
    };
    let (offset, stride) = (u64::from(p.offset), u64::from(p.stride));
    // Only plane 0 exists for the accepted formats, so its width is
    // the buffer's.
    if stride < w * BYTES_PER_PIXEL {
        return Err(Reject::StrideTooSmall { plane: i });
    }
    if !p.stride.is_multiple_of(layout.stride_align) {
        return Err(Reject::StrideAlignment { plane: i });
    }
    if !layout.offset_allowed && p.offset != 0 {
        return Err(Reject::OffsetNotAllowed { plane: i });
    }
    if !p.offset.is_multiple_of(4) {
        return Err(Reject::OffsetAlignment { plane: i });
    }
    // No u64 overflow: both factors are below 2^32. (`>=` would
    // mean the same: offset and stride are multiples of 4 here, so
    // the sum is never the odd u32::MAX.)
    if offset + stride * h > u64::from(u32::MAX) {
        return Err(Reject::U32Overflow { plane: i });
    }
    let rows = round_up(h, u64::from(layout.row_align));
    if offset + stride * rows > buffer_size {
        return Err(Reject::OutOfBounds { plane: i });
    }
    Ok(ValidPlane {
        fd: fd.fd,
        id,
        offset: p.offset,
        stride: p.stride,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NVIDIA block-linear, 16-GOB blocks (128 rows), as S5a's 4K
    /// buffers are allocated.
    const NV: u64 = 0x0300_0000_00e0_8014;
    const NV_H0: u64 = 0x0300_0000_0060_6010;
    const MAIN: u64 = 0xe280;
    const SIZE_4K: Size = Size {
        width: 3840,
        height: 2160,
    };
    /// 15360 * 2176 (2160 rows padded to 128).
    const NV_4K_BYTES: u64 = 33_423_360;

    fn feedback() -> Feedback {
        let pairs = [(AB24, MOD_LINEAR), (AB24, NV), (AB24, NV_H0), (AB30, NV)];
        Feedback {
            interface_version: 5,
            main_device: MAIN,
            main_exporter: Some("drm".to_owned()),
            tranches: vec![Tranche {
                target_device: MAIN,
                pairs: pairs
                    .into_iter()
                    .map(|(fourcc, modifier)| FormatPair { fourcc, modifier })
                    .collect(),
            }],
        }
    }

    fn request(size: Size) -> Request {
        Request {
            size,
            pool_slots: 4,
            serial: 9,
        }
    }

    const ID: FileId = FileId { dev: 0xe, ino: 42 };

    fn facts(fs_magic: u64, size: Option<u64>, exporter: Option<&str>) -> FdFacts {
        FdFacts::for_tests(fs_magic, size, exporter, Some(ID))
    }

    fn frame(size: Size, modifier: u64, offset: u32, stride: u32) -> FrameReady {
        let mut planes = [Plane::default(); MAX_PLANES];
        planes[0] = Plane { offset, stride };
        FrameReady {
            slot: 0,
            size,
            fourcc: AB24,
            modifier,
            n_planes: 1,
            planes,
            pts_ns: 7,
            duration_ns: 41_708_333,
            sequence: 5,
        }
    }

    fn dmabuf(size: u64) -> Vec<ReceivedFd<()>> {
        vec![ReceivedFd::new(
            (),
            facts(DMA_BUF_MAGIC, Some(size), Some("drm")),
        )]
    }

    fn nv_4k() -> FrameReady {
        frame(SIZE_4K, NV, 0, 15360)
    }

    /// Validates against the default feedback, a 4K request and one
    /// dmabuf of `bytes`.
    fn check(f: &FrameReady, bytes: u64) -> Result<ValidatedFrame<()>, Reject> {
        validate(f, dmabuf(bytes), false, &feedback(), &request(f.size))
    }

    #[test]
    fn real_buffers_are_accepted_with_every_field_carried_over() {
        let mut f = nv_4k();
        f.slot = 3;
        let v = check(&f, NV_4K_BYTES).expect("S5a's 4K buffer");
        assert_eq!((v.slot(), v.width(), v.height()), (3, 3840, 2160));
        assert_eq!((v.fourcc(), v.modifier()), (AB24, NV));
        assert_eq!((v.serial(), v.sequence()), (9, 5));
        assert_eq!(v.duration(), Some(Duration::from_nanos(41_708_333)));
        assert_eq!(v.planes().len(), 1);
        assert_eq!(v.planes()[0].id(), ID);
        assert_eq!((v.planes()[0].offset(), v.planes()[0].stride()), (0, 15360));
        assert_eq!(v.modifier_hi_lo(), (0x0300_0000, 0x00e0_8014));
        let p = v.into_planes();
        assert_eq!(*p[0].fd(), ());

        // 1080p block-linear (7680 * 1152) and LINEAR at exactly
        // stride * height, with an offset of one row (S5d a2, a14, a15).
        let hd = Size {
            width: 1920,
            height: 1080,
        };
        assert!(check(&frame(hd, NV, 0, 7680), 8_847_360).is_ok());
        assert!(check(&frame(SIZE_4K, MOD_LINEAR, 0, 15360), 33_177_600).is_ok());
        let tall = Size {
            width: 3840,
            height: 2159,
        };
        let v = check(&frame(tall, MOD_LINEAR, 15360, 15360), 33_177_600).expect("in bounds");
        assert_eq!(
            (v.planes()[0].offset(), v.planes()[0].stride()),
            (15360, 15360)
        );
    }

    #[test]
    fn old_interface() {
        let mut fb = feedback();
        fb.interface_version = 3;
        let r = validate(&nv_4k(), dmabuf(NV_4K_BYTES), false, &fb, &request(SIZE_4K));
        assert_eq!(r, Err(Reject::OldInterface(3)));
        fb.interface_version = 4;
        let r = validate(&nv_4k(), dmabuf(NV_4K_BYTES), false, &fb, &request(SIZE_4K));
        assert!(r.is_ok(), "{r:?}");
    }

    #[test]
    fn fds_truncated() {
        let r = validate(
            &nv_4k(),
            dmabuf(NV_4K_BYTES),
            true,
            &feedback(),
            &request(SIZE_4K),
        );
        assert_eq!(r, Err(Reject::FdsTruncated));
    }

    #[test]
    fn fd_count() {
        let r = validate(
            &nv_4k(),
            Vec::<ReceivedFd<()>>::new(),
            false,
            &feedback(),
            &request(SIZE_4K),
        );
        assert_eq!(r, Err(Reject::FdCount { planes: 1, fds: 0 }));
        let mut two = dmabuf(NV_4K_BYTES);
        two.extend(dmabuf(NV_4K_BYTES));
        let r = validate(&nv_4k(), two, false, &feedback(), &request(SIZE_4K));
        assert_eq!(r, Err(Reject::FdCount { planes: 1, fds: 2 }));
        // A plane count the parser would refuse is refused here too.
        for n in [0, 5] {
            let mut f = nv_4k();
            f.n_planes = n;
            let fds: Vec<_> = (0..n).flat_map(|_| dmabuf(NV_4K_BYTES)).collect();
            let got = fds.len();
            let r = validate(&f, fds, false, &feedback(), &request(SIZE_4K));
            assert_eq!(
                r,
                Err(Reject::FdCount {
                    planes: n,
                    fds: got
                })
            );
        }
    }

    #[test]
    fn slot_out_of_range() {
        let mut f = nv_4k();
        f.slot = 4;
        assert_eq!(check(&f, NV_4K_BYTES), Err(Reject::SlotOutOfRange(4)));
        // The pool the helper announced, and never more than MAX_SLOTS.
        f.slot = 1;
        let small = Request {
            size: SIZE_4K,
            pool_slots: 1,
            serial: 9,
        };
        let r = validate(&f, dmabuf(NV_4K_BYTES), false, &feedback(), &small);
        assert_eq!(r, Err(Reject::SlotOutOfRange(1)));
        f.slot = 4;
        let big = Request {
            size: SIZE_4K,
            pool_slots: 9,
            serial: 9,
        };
        let r = validate(&f, dmabuf(NV_4K_BYTES), false, &feedback(), &big);
        assert_eq!(r, Err(Reject::SlotOutOfRange(4)));
    }

    #[test]
    fn format_not_allowed() {
        let mut f = nv_4k();
        // C8: a real DRM format the compositor may advertise.
        f.fourcc = fourcc(*b"C8  ");
        assert_eq!(
            check(&f, NV_4K_BYTES),
            Err(Reject::FormatNotAllowed(f.fourcc))
        );
    }

    #[test]
    fn plane_count_for_format() {
        // Four planes, each with its fd: a count the format refuses, not
        // a broken message.
        let mut f = nv_4k();
        f.n_planes = 4;
        let fds: Vec<_> = (0..4).flat_map(|_| dmabuf(NV_4K_BYTES)).collect();
        let r = validate(&f, fds, false, &feedback(), &request(SIZE_4K));
        assert_eq!(
            r,
            Err(Reject::PlaneCountForFormat {
                format: AB24,
                planes: 4
            })
        );

        let mut f = nv_4k();
        f.n_planes = 2;
        f.planes[1] = f.planes[0];
        let mut fds = dmabuf(NV_4K_BYTES);
        fds.extend(dmabuf(NV_4K_BYTES));
        let r = validate(&f, fds, false, &feedback(), &request(SIZE_4K));
        assert_eq!(
            r,
            Err(Reject::PlaneCountForFormat {
                format: AB24,
                planes: 2
            })
        );
    }

    #[test]
    fn modifier_not_allowed() {
        for m in [
            MOD_INVALID,
            // AMD, and an Intel CCS layout.
            0x0200_0000_0000_0001,
            0x0100_0000_0000_0004,
            // NVIDIA with h = 6, with g = 1 and 3, without bit 4, and
            // with each reserved field set.
            0x0300_0000_00e0_8016,
            0x0300_0000_00d0_8014,
            0x0300_0000_00f0_8014,
            0x0300_0000_00e0_8004,
            0x0300_0000_00e0_8034,
            0x0300_0000_00e0_8214,
            0x0300_0000_10e0_8014,
            0x0380_0000_00e0_8014,
            // Bits 26 and 27, reserved like the rest of 26..=55.
            0x0300_0000_04e0_8014,
            0x0300_0000_08e0_8014,
            // NVIDIA's low bits under another vendor, or none.
            0x0200_0000_00e0_8014,
            0x0000_0000_00e0_8014,
        ] {
            let mut f = nv_4k();
            f.modifier = m;
            assert_eq!(
                check(&f, NV_4K_BYTES),
                Err(Reject::ModifierNotAllowed(m)),
                "{m:#x}"
            );
        }
    }

    #[test]
    fn not_advertised() {
        // Allowed by Nimbus but not in the feedback (S5d a13: niri would
        // import it, a stricter compositor would not).
        let mut f = nv_4k();
        f.modifier = I915_X_TILED;
        let pair = FormatPair {
            fourcc: AB24,
            modifier: I915_X_TILED,
        };
        assert_eq!(check(&f, NV_4K_BYTES), Err(Reject::NotAdvertised(pair)));
        // Advertised only on another device.
        let mut fb = feedback();
        fb.main_device = 0xe281;
        let r = validate(&nv_4k(), dmabuf(NV_4K_BYTES), false, &fb, &request(SIZE_4K));
        assert!(matches!(r, Err(Reject::NotAdvertised(_))), "{r:?}");
    }

    #[test]
    fn dimensions() {
        for (w, h) in [
            (0, 2160),
            (3840, 0),
            (MAX_DIMENSION + 1, 64),
            (64, MAX_DIMENSION + 1),
        ] {
            let s = Size {
                width: w,
                height: h,
            };
            let f = frame(s, MOD_LINEAR, 0, 0x0001_0000);
            assert_eq!(check(&f, u64::MAX), Err(Reject::Dimensions(s)));
        }
        // The largest size is fine.
        let s = Size {
            width: MAX_DIMENSION,
            height: 64,
        };
        assert!(check(&frame(s, MOD_LINEAR, 0, MAX_DIMENSION * 4), u64::MAX).is_ok());
        let s = Size {
            width: 1,
            height: MAX_DIMENSION,
        };
        assert!(check(&frame(s, MOD_LINEAR, 0, 4), u64::MAX).is_ok());
    }

    #[test]
    fn unexpected_size() {
        // S5d a3: a 4K buffer claimed as 1080p; fine for the compositor,
        // wrong for the viewport Nimbus set up.
        let hd = Size {
            width: 1920,
            height: 1080,
        };
        let f = frame(hd, NV, 0, 15360);
        let r = validate(
            &f,
            dmabuf(NV_4K_BYTES),
            false,
            &feedback(),
            &request(SIZE_4K),
        );
        assert_eq!(r, Err(Reject::UnexpectedSize(hd)));
    }

    #[test]
    fn not_dmabuf() {
        let tmpfs = vec![ReceivedFd::new(
            (),
            facts(0x0102_1994, Some(NV_4K_BYTES), Some("drm")),
        )];
        let r = validate(&nv_4k(), tmpfs, false, &feedback(), &request(SIZE_4K));
        assert_eq!(r, Err(Reject::NotDmabuf { plane: 0 }));
    }

    #[test]
    fn no_size() {
        let unknown = vec![ReceivedFd::new((), facts(DMA_BUF_MAGIC, None, Some("drm")))];
        let r = validate(&nv_4k(), unknown, false, &feedback(), &request(SIZE_4K));
        assert_eq!(r, Err(Reject::NoSize { plane: 0 }));
    }

    #[test]
    fn unknown_main_exporter() {
        let mut fb = feedback();
        fb.main_exporter = None;
        let r = validate(&nv_4k(), dmabuf(NV_4K_BYTES), false, &fb, &request(SIZE_4K));
        assert_eq!(r, Err(Reject::UnknownMainExporter));
    }

    #[test]
    fn foreign_exporter() {
        // An Intel buffer, a udmabuf (the S5d incident's buffers), and a
        // dmabuf whose exporter could not be read.
        for exporter in [Some("i915"), Some("udmabuf"), None] {
            let fds = vec![ReceivedFd::new(
                (),
                facts(DMA_BUF_MAGIC, Some(NV_4K_BYTES), exporter),
            )];
            let r = validate(&nv_4k(), fds, false, &feedback(), &request(SIZE_4K));
            assert_eq!(r, Err(Reject::ForeignExporter { plane: 0 }), "{exporter:?}");
        }
        // On an Intel main device, Intel's buffers are the right ones.
        let mut fb = feedback();
        fb.main_exporter = Some("i915".to_owned());
        let fds = vec![ReceivedFd::new(
            (),
            facts(DMA_BUF_MAGIC, Some(NV_4K_BYTES), Some("i915")),
        )];
        assert!(validate(&nv_4k(), fds, false, &fb, &request(SIZE_4K)).is_ok());
    }

    #[test]
    fn exporters_by_driver() {
        assert_eq!(exporter_for_driver("nvidia"), Some("drm"));
        assert_eq!(exporter_for_driver("i915"), Some("i915"));
        for unmeasured in ["amdgpu", "xe", "nouveau", "udmabuf", ""] {
            assert_eq!(exporter_for_driver(unmeasured), None, "{unmeasured}");
        }
    }

    #[test]
    fn no_identity() {
        let fds = vec![ReceivedFd::new(
            (),
            FdFacts::for_tests(DMA_BUF_MAGIC, Some(NV_4K_BYTES), Some("drm"), None),
        )];
        let r = validate(&nv_4k(), fds, false, &feedback(), &request(SIZE_4K));
        assert_eq!(r, Err(Reject::NoIdentity { plane: 0 }));
    }

    #[test]
    fn hints_are_held_to_sane_values() {
        let now = 5_000_000_000u64;
        let at = |pts_ns| {
            let mut f = nv_4k();
            f.pts_ns = pts_ns;
            check(&f, NV_4K_BYTES).unwrap().present_at(now)
        };
        assert_eq!(at(0), now);
        assert_eq!(at(now - 1), now);
        assert_eq!(at(now + 7), now + 7);
        assert_eq!(at(now + MAX_LEAD_NS), now + MAX_LEAD_NS);
        assert_eq!(at(u64::MAX), now + MAX_LEAD_NS);
        let late = check(&nv_4k(), NV_4K_BYTES).unwrap().present_at(u64::MAX);
        assert_eq!(late, u64::MAX);
        let duration = |duration_ns| {
            let mut f = nv_4k();
            f.duration_ns = duration_ns;
            check(&f, NV_4K_BYTES).unwrap().duration()
        };
        assert_eq!(duration(0), None);
        assert_eq!(duration(1), Some(Duration::from_nanos(1)));
        assert_eq!(duration(10_000_000_000), Some(MAX_FRAME_DURATION));
        assert_eq!(duration(10_000_000_001), None);
        assert_eq!(duration(u64::MAX), None);
    }

    #[test]
    fn stride_too_small() {
        assert_eq!(
            check(&frame(SIZE_4K, NV, 0, 15296), u64::MAX),
            Err(Reject::StrideTooSmall { plane: 0 })
        );
        assert_eq!(
            check(&frame(SIZE_4K, MOD_LINEAR, 0, 15356), u64::MAX),
            Err(Reject::StrideTooSmall { plane: 0 })
        );
    }

    #[test]
    fn stride_alignment() {
        // 15424 is a multiple of 64; 15392 only of 32.
        assert!(check(&frame(SIZE_4K, NV, 0, 15424), u64::MAX).is_ok());
        assert_eq!(
            check(&frame(SIZE_4K, NV, 0, 15392), u64::MAX),
            Err(Reject::StrideAlignment { plane: 0 })
        );
        assert_eq!(
            check(&frame(SIZE_4K, MOD_LINEAR, 0, 15362), u64::MAX),
            Err(Reject::StrideAlignment { plane: 0 })
        );
    }

    #[test]
    fn offset_not_allowed() {
        assert_eq!(
            check(&frame(SIZE_4K, NV, 64, 15360), u64::MAX),
            Err(Reject::OffsetNotAllowed { plane: 0 })
        );
    }

    #[test]
    fn offset_alignment() {
        assert_eq!(
            check(&frame(SIZE_4K, MOD_LINEAR, 2, 15360), u64::MAX),
            Err(Reject::OffsetAlignment { plane: 0 })
        );
    }

    #[test]
    fn u32_overflow() {
        // S5d b3. Stride 0x7_fffc at 8192 rows is 4 GiB minus 32 KiB:
        // fits; one more row of offset does not.
        let s = Size {
            width: 64,
            height: MAX_DIMENSION,
        };
        let stride = 0x0007_fffc;
        let end = u64::from(stride) * u64::from(MAX_DIMENSION);
        let room = u32::try_from(u64::from(u32::MAX) - end).unwrap();
        let fits = room / 4 * 4;
        assert!(check(&frame(s, MOD_LINEAR, fits, stride), u64::MAX).is_ok());
        assert_eq!(
            check(&frame(s, MOD_LINEAR, fits + 4, stride), u64::MAX),
            Err(Reject::U32Overflow { plane: 0 })
        );
    }

    #[test]
    fn out_of_bounds() {
        // S5d r1/r2: stride * height fits, the padded rows do not.
        assert_eq!(
            check(&nv_4k(), 33_177_600),
            Err(Reject::OutOfBounds { plane: 0 })
        );
        assert!(check(&nv_4k(), NV_4K_BYTES).is_ok());
        assert_eq!(
            check(&nv_4k(), NV_4K_BYTES - 1),
            Err(Reject::OutOfBounds { plane: 0 })
        );
        // S5d b1 and b4: an offset past the end, a 4 KiB buffer as 4K.
        let tall = Size {
            width: 3840,
            height: 2159,
        };
        assert_eq!(
            check(&frame(tall, MOD_LINEAR, 15364, 15360), 33_177_600),
            Err(Reject::OutOfBounds { plane: 0 })
        );
        assert_eq!(
            check(&frame(SIZE_4K, MOD_LINEAR, 0, 15360), 4096),
            Err(Reject::OutOfBounds { plane: 0 })
        );
    }

    #[test]
    fn every_layout_pads_to_its_own_tile() {
        let cases = [
            (MOD_LINEAR, 1, 4, true),
            (I915_X_TILED, 8, 512, false),
            (I915_Y_TILED, 32, 128, false),
            (I915_4_TILED, 32, 128, false),
            (NV_H0, 8, 64, false),
            (0x0300_0000_0060_6015, 256, 64, false),
            (0x0300_0000_00e0_8014, 128, 64, false),
        ];
        for (m, row_align, stride_align, offset_allowed) in cases {
            assert_eq!(
                layout(m),
                Some(Layout {
                    row_align,
                    stride_align,
                    offset_allowed
                }),
                "{m:#x}"
            );
        }
    }

    #[test]
    fn format_list_is_what_the_validator_accepts() {
        let mut fb = feedback();
        let pair = |fourcc, modifier| FormatPair { fourcc, modifier };
        fb.tranches[0].pairs.extend([
            pair(AB24, MOD_INVALID),
            pair(fourcc(*b"C8  "), MOD_LINEAR),
            pair(AB24, NV),
        ]);
        fb.tranches.push(Tranche {
            target_device: 0xe281,
            pairs: vec![pair(XB24, MOD_LINEAR)],
        });
        fb.tranches.push(Tranche {
            target_device: MAIN,
            pairs: vec![pair(XR24, I915_X_TILED)],
        });
        let list = FormatList::from_feedback(&fb);
        assert_eq!(list.main_device(), MAIN);
        assert_eq!(
            list.pairs(),
            [
                pair(AB24, MOD_LINEAR),
                pair(AB24, NV),
                pair(AB24, NV_H0),
                pair(AB30, NV),
                pair(XR24, I915_X_TILED),
            ]
        );
    }

    #[test]
    fn format_list_stops_at_the_cap() {
        let pairs = (0..200u64)
            .map(|h| FormatPair {
                fourcc: AB24,
                // NVIDIA block-linear with distinct page kinds (k).
                modifier: 0x0300_0000_0000_0010 | (h << 12) & 0xff000 | 4,
            })
            .collect::<Vec<_>>();
        let fb = Feedback {
            interface_version: 5,
            main_device: MAIN,
            main_exporter: Some("drm".to_owned()),
            tranches: vec![Tranche {
                target_device: MAIN,
                pairs: pairs.clone(),
            }],
        };
        let list = FormatList::from_feedback(&fb);
        assert_eq!(list.pairs().len(), MAX_FORMATS);
        assert_eq!(list.pairs(), &pairs[..MAX_FORMATS]);
    }
}
