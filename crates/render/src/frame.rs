// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What leaves the pool: plain data for the frame protocol to send.
//!
//! This is the seam between the render core and the frame protocol (a
//! crate of its own, which this one does not depend on). The protocol
//! sends each buffer's plane fds and [`BufferLayout`] once per pool (a
//! [`BufferView`]), then, per frame, the slot, the generation and the
//! fence of a [`Frame`].
//!
//! Plain types, not a trait: the producer does not need to know how a
//! frame is sent, and the protocol crate can convert these to its wire
//! messages without the render core naming any of its types. A trait
//! (`FrameSink`) was the alternative; it would make the render loop
//! generic for no gain while there is one consumer.
//!
//! The pts is not here: the render thread may not read properties on the
//! mpv handle (`render.h`, "Threading"; with
//! `MPV_RENDER_PARAM_ADVANCED_CONTROL` a blocked render thread deadlocks
//! the core). What the render API does give the render thread is the
//! frame's target display time, [`Frame::target_time_ns`], on mpv's
//! clock ([`Core::clock_ns`](crate::Core::clock_ns)). That is what the
//! frame protocol sends as the frame's presentation time (spike S5e).

use std::os::fd::{BorrowedFd, OwnedFd};

use crate::format::{Fourcc, Modifier};
use crate::slots::{Generation, Sequence, SlotId};

/// One plane of a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneLayout {
    /// Bytes from the start of the plane's dmabuf.
    pub offset: u32,
    /// Bytes per row (for tiled modifiers, as the driver defines it).
    pub stride: u32,
}

/// How a buffer's memory is laid out; the same for every buffer of a
/// pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferLayout {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The format.
    pub fourcc: Fourcc,
    /// The layout of the format in memory.
    pub modifier: Modifier,
    /// One to four planes, in order.
    pub planes: Vec<PlaneLayout>,
}

/// One buffer of the pool, as the consumer imports it.
#[derive(Debug)]
pub struct BufferView<'a> {
    /// Its index in the pool.
    pub slot: SlotId,
    /// The pool's allocation.
    pub generation: Generation,
    /// The pool's layout.
    pub layout: &'a BufferLayout,
    /// One dmabuf fd per plane, owned by the pool; send them, or
    /// `try_clone_to_owned` to keep them.
    pub fds: Vec<BorrowedFd<'a>>,
}

/// One rendered frame, ready to be shown once its fence signals.
#[derive(Debug)]
pub struct Frame<'a> {
    /// The buffer it is in.
    pub buffer: BufferView<'a>,
    /// A `sync_file` that signals when the GPU has finished the frame
    /// (`EGL_ANDROID_native_fence_sync`).
    pub fence: OwnedFd,
    /// Counts the frames the pool has submitted, from 1; the consumer's
    /// release names it.
    pub sequence: Sequence,
    /// When mpv wants the frame on screen, in nanoseconds of
    /// [`Core::clock_ns`](crate::Core::clock_ns); `None` when mpv gives
    /// none (redraws, display sync modes).
    pub target_time_ns: Option<i64>,
    /// A redraw of the frame before (paused, an option changed), not a
    /// new video frame.
    pub redraw: bool,
}

/// The size and the number of buffers of a pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolConfig {
    width: u32,
    height: u32,
    count: u8,
}

/// A pool size the render core does not allocate.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PoolConfigError {
    /// Outside [`PoolConfig::MIN_BUFFERS`]..=[`PoolConfig::MAX_BUFFERS`].
    #[error("a pool has 3 or 4 buffers, not {0}")]
    Count(u8),
    /// Zero, or more than [`PoolConfig::MAX_SIDE`].
    #[error("a buffer of {0}x{1} pixels")]
    Size(u32, u32),
}

impl PoolConfig {
    /// One on screen, one queued, one being rendered.
    pub const MIN_BUFFERS: u8 = 3;
    /// One more for a compositor that holds two.
    pub const MAX_BUFFERS: u8 = 4;
    /// 8K. The pool renders at the size of the video area, not the
    /// video's; a larger side is a bug or a hostile request, and 8192 ×
    /// 8192 × 4 bytes is already 256 MiB per buffer.
    pub const MAX_SIDE: u32 = 8192;

    /// A pool of `count` buffers of `width` × `height` pixels.
    ///
    /// # Errors
    /// See [`PoolConfigError`].
    pub fn new(width: u32, height: u32, count: u8) -> Result<Self, PoolConfigError> {
        if !(Self::MIN_BUFFERS..=Self::MAX_BUFFERS).contains(&count) {
            return Err(PoolConfigError::Count(count));
        }
        if width == 0 || height == 0 || width > Self::MAX_SIDE || height > Self::MAX_SIDE {
            return Err(PoolConfigError::Size(width, height));
        }
        Ok(Self {
            width,
            height,
            count,
        })
    }

    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Number of buffers.
    #[must_use]
    pub fn count(&self) -> u8 {
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_have_three_or_four_buffers_of_a_sane_size() {
        let c = PoolConfig::new(3840, 2160, 3).unwrap();
        assert_eq!((c.width(), c.height(), c.count()), (3840, 2160, 3));
        assert!(PoolConfig::new(1, 1, 4).is_ok());
        assert!(PoolConfig::new(8192, 8192, 4).is_ok());
        assert_eq!(PoolConfig::new(64, 64, 2), Err(PoolConfigError::Count(2)));
        assert_eq!(PoolConfig::new(64, 64, 5), Err(PoolConfigError::Count(5)));
        assert_eq!(PoolConfig::new(0, 64, 3), Err(PoolConfigError::Size(0, 64)));
        assert_eq!(PoolConfig::new(64, 0, 3), Err(PoolConfigError::Size(64, 0)));
        assert_eq!(
            PoolConfig::new(8193, 64, 3),
            Err(PoolConfigError::Size(8193, 64))
        );
        assert_eq!(
            PoolConfig::new(64, 8193, 3),
            Err(PoolConfigError::Size(64, 8193))
        );
    }
}
