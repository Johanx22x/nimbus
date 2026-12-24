// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The player helper's render core (ADR 0033): libmpv renders headless on
//! one GPU into a pool of dmabufs, each frame with a native fence, ready
//! for the frame protocol to send to Nimbus.
//!
//! Only the helper process links this crate. Nimbus's own process never
//! does: that is the point of the helper (ADR 0031, the M4 plan's option
//! 2b), so none of libmpv, EGL or GBM is in the process that holds the
//! tracker token.
//!
//! The pieces, from the bottom:
//!
//! - [`Display`] and [`Context`]: EGL device platform, surfaceless, chosen
//!   by DRM render node ([`device`]).
//! - [`Mpv`]: the core, with M3's flags turned into library options
//!   ([`options`]).
//! - [`RenderContext`]: libmpv's OpenGL render API, its update callback
//!   and advanced control.
//! - [`BufferPool`]: 3 or 4 [`RenderTarget`]s in a format and modifier
//!   from the caller's allow-list ([`mod@format`]), their slots ([`slots`]).
//! - [`Context::fence`]: a `sync_file` per frame.
//! - [`frame`]: the plain data that leaves the pool, the seam with the
//!   frame protocol.
//!
//! All `unsafe` code is in [`ffi`]; every other module denies it. The pure
//! logic (format choice, slot accounting, option encoding, device
//! matching) has no FFI and is tested without a GPU; the GPU tests are
//! `#[ignore]`d, run by hand (`ffi::gpu_tests` says how).
//!
//! A sketch of the helper's render thread:
//!
//! ```no_run
//! # fn main() -> Result<(), render::Error> {
//! use render::*;
//! let node = std::path::Path::new("/dev/dri/renderD128");
//! let display = Display::open(node)?;
//! let context = display.create_context()?;
//! let options = OptionSet::for_helper(["--hwdec=auto-safe"], &ConfigPolicy::Isolated)?;
//! let mpv = Mpv::new(&options)?;
//! let params = RenderParams { advanced_control: true, ..RenderParams::default() };
//! let mut rc = RenderContext::new(&mpv.core(), &context, params)?;
//! let allow = AllowList::new([FormatModifier {
//!     fourcc: Fourcc::ABGR8888,
//!     modifier: Modifier(0x0300_0000_00e0_8014),
//! }]);
//! let mut pool = BufferPool::new(&context, None, PoolConfig::new(1920, 1080, 3)?, &allow)?;
//! loop {
//!     rc.signal().wait(None)?;
//!     if !rc.update()?.frame {
//!         continue;
//!     }
//!     let Some(slot) = pool.acquire() else { continue };
//!     let info = rc.next_frame_info()?;
//!     rc.render(pool.target(slot)?, RenderOptions::default())?;
//!     let fence = context.fence()?;
//!     let frame = pool.submit(slot, fence, info)?;
//!     // Send `frame`; on the consumer's release, `pool.release(..)`;
//!     // on its presentation feedback, `rc.report_swap()`.
//!     # drop(frame);
//! }
//! # }
//! ```

// EGL, GBM and dmabufs: Linux only. Elsewhere the crate is empty, and
// nothing builds it but `cargo check --workspace`.
#![cfg(target_os = "linux")]

pub mod device;
pub mod ffi;
pub mod format;
pub mod frame;
pub mod options;
pub mod pool;
pub mod slots;

use std::path::PathBuf;

#[cfg(feature = "readback")]
pub use ffi::read_back;
pub use ffi::{
    Context, Core, Display, Event, FrameInfo, GbmDevice, Mpv, RenderContext, RenderOptions,
    RenderParams, RenderTarget, UpdateFlags, UpdateSignal, Waker,
};
pub use format::{AllowList, DriverModifier, FormatModifier, Fourcc, Modifier, Strategy};
pub use frame::{BufferLayout, BufferView, Frame, PlaneLayout, PoolConfig, PoolConfigError};
pub use options::{ConfigPolicy, MpvOption, OptionError, OptionSet, OptionValue};
pub use pool::BufferPool;
pub use slots::{Generation, Release, Sequence, SlotError, SlotId, SlotTable};

/// Everything that can fail in the render core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An EGL call failed with this `eglGetError` code.
    #[error("{call} failed: EGL error {code:#x}")]
    Egl {
        /// The call.
        call: &'static str,
        /// `eglGetError`.
        code: i32,
    },
    /// A GL call left this `glGetError` code (or a framebuffer status).
    #[error("{call} failed: GL error {code:#x}")]
    Gl {
        /// The call.
        call: &'static str,
        /// `glGetError` or `glCheckFramebufferStatus`.
        code: u32,
    },
    /// A libmpv call failed.
    #[error("{call} failed: {message}")]
    Mpv {
        /// The call.
        call: &'static str,
        /// The `mpv_error` code.
        code: i32,
        /// `mpv_error_string`.
        message: String,
    },
    /// A system call (or GBM, which reports through `errno`) failed.
    #[error("{call} failed: {source}")]
    Os {
        /// The call.
        call: &'static str,
        /// The error.
        source: std::io::Error,
    },
    /// The EGL or GL implementation lacks an entry point.
    #[error("no entry point {0}")]
    MissingEntryPoint(&'static str),
    /// The display lacks an extension the render core needs.
    #[error("the EGL display lacks {0}")]
    MissingExtension(&'static str),
    /// No EGL device for this render node initialised.
    #[error("no usable EGL device for {0:?}")]
    NoDevice(PathBuf),
    /// The GBM device is on another GPU than the EGL display; both are
    /// given as their sysfs device paths.
    #[error("the GBM device ({gbm:?}) is not on the display's GPU ({display:?})")]
    GpuMismatch {
        /// The display's GPU.
        display: PathBuf,
        /// The GBM device's GPU.
        gbm: PathBuf,
    },
    /// This GPU's EGL display is already open in this process; open one
    /// [`Display`] per GPU and make every context on it.
    #[error("the EGL display for {0:?} is already open")]
    AlreadyOpen(PathBuf),
    /// Nothing on the allow-list could be rendered; why, per strategy.
    #[error("no format on the allow-list renders here: {0:?}")]
    NoFormat(Vec<String>),
    /// A buffer came out in a layout the allow-list does not have.
    #[error("buffer in {fourcc:?} {modifier:?}, not on the allow-list")]
    NotAllowed {
        /// The format it came out in.
        fourcc: Fourcc,
        /// The layout it came out in.
        modifier: Modifier,
    },
    /// A buffer the render core cannot use or hand out.
    #[error("unusable buffer: {0}")]
    Buffer(&'static str),
    /// A string for libmpv holds a NUL byte.
    #[error("a string for libmpv holds a NUL byte")]
    Nul,
    /// See [`OptionError`].
    #[error(transparent)]
    Option(#[from] OptionError),
    /// See [`SlotError`].
    #[error(transparent)]
    Slot(#[from] SlotError),
    /// See [`PoolConfigError`].
    #[error(transparent)]
    PoolConfig(#[from] PoolConfigError),
}
