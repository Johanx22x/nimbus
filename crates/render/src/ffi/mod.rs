// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every `unsafe` block of the crate, behind safe types (ADR 0033).
//!
//! - `sys`: the C declarations, nothing else.
//! - [`egl`]: [`Display`], [`Context`] and native fences.
//! - [`target`]: [`RenderTarget`], a texture and framebuffer on a dmabuf.
//! - [`gbm`]: [`GbmDevice`] for allocated layouts.
//! - [`mpv`]: the libmpv core, [`Mpv`].
//! - [`render`]: the libmpv render API, [`RenderContext`].
//!
//! Each module lists its own safety model at the top. The rest of the
//! crate denies `unsafe_code`.

pub mod egl;
pub mod gbm;
pub mod mpv;
pub mod render;
pub(crate) mod sys;
pub mod target;

#[cfg(test)]
mod gpu_tests;

pub use egl::{Context, Display};
pub use gbm::GbmDevice;
pub use mpv::{Core, Event, Mpv, Waker};
pub use render::{
    FrameInfo, RenderContext, RenderOptions, RenderParams, UpdateFlags, UpdateSignal,
};
pub use target::RenderTarget;
#[cfg(feature = "readback")]
pub use target::read_back;
