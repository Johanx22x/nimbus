// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The video in Nimbus's window (M4, ADR 0035): the player helper's frames
//! on a Wayland subsurface under GPUI's window, imported by the
//! compositor and never touched by Nimbus's CPU or GPU.
//!
//! - [`VideoSurface`]: the subsurface, from the window's raw handles.
//!   The window draws a hole where the video goes and tells it where
//!   ([`VideoSurface::place`]), each frame ([`VideoSurface::painted`]).
//! - [`VideoSurface::sink`]: a [`player::FrameSink`] for each helper
//!   session.
//! - `machine`: what to do, with no I/O: spike S5b's rules (slots,
//!   releases, the sync hold, the readiness check, the watchdog).
//!
//! The only `unsafe` code is in `ffi` (ADR 0035): our connection on
//! GPUI's display.

// A Wayland subsurface: Linux only. Elsewhere the crate is empty, and
// Nimbus plays in mpv's own window.
#![cfg(target_os = "linux")]

mod ffi;
pub mod machine;
mod panic;
mod surface;

pub use machine::{Rect, Stack, Stats};
pub use surface::VideoSurface;

/// The video's buffers are this shape, and the area shows them fitted in
/// it ([`fit`]): mpv letterboxes other shapes inside the buffer, so a
/// resize never stretches the picture.
pub const ASPECT: (u32, u32) = (16, 9);

/// The narrowest and widest buffers asked for, in pixels.
pub const BUFFER_WIDTHS: (u32, u32) = (640, 3840);

/// Why the subsurface could not be made. Nimbus then plays in mpv's own
/// window.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AttachError {
    /// The window is not a Wayland one.
    #[error("not a Wayland window")]
    NotWayland,
    /// The connection failed.
    #[error("the Wayland connection failed")]
    Connection,
    /// The compositor lacks a global the importer needs.
    #[error("the compositor has no {0}")]
    Missing(&'static str),
    /// The compositor did not answer in time.
    #[error("the compositor did not answer in time")]
    Timeout,
    /// No dmabuf feedback came for the subsurface.
    #[error("no dmabuf feedback for the video surface")]
    NoFeedback,
    /// The compositor's main device is not a render node.
    #[error("the compositor's main device is not a render node")]
    NotARenderNode,
    /// The event thread could not start.
    #[error("cannot start the video thread: {0}")]
    Thread(std::io::Error),
}

/// The buffer size for an area `width` physical pixels wide: [`ASPECT`],
/// even sides, within [`BUFFER_WIDTHS`].
#[must_use]
pub fn buffer_size(width: u32) -> frame::Size {
    let (w, h) = ASPECT;
    let width = width.clamp(BUFFER_WIDTHS.0, BUFFER_WIDTHS.1);
    // A multiple of 2 * w, so that the height is even too.
    let unit = 2 * w;
    let width = width.div_ceil(unit) * unit;
    frame::Size {
        width,
        height: width / w * h,
    }
}

/// The largest [`ASPECT`] rectangle inside `area`, centred, in whole
/// logical pixels.
#[must_use]
pub fn fit(area: Rect) -> Rect {
    if area.is_empty() {
        return Rect {
            width: 0,
            height: 0,
            ..area
        };
    }
    let (w, h) = (i64::from(ASPECT.0), i64::from(ASPECT.1));
    let (aw, ah) = (i64::from(area.width), i64::from(area.height));
    let (width, height) = if aw * h <= ah * w {
        (aw, aw * h / w)
    } else {
        (ah * w / h, ah)
    };
    // Within the area's i32 sides, so these fit.
    let width = i32::try_from(width).unwrap_or(area.width);
    let height = i32::try_from(height).unwrap_or(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::{Rect, buffer_size, fit};

    #[test]
    fn buffers_are_wide_even_and_bounded() {
        let s = buffer_size(1920);
        assert_eq!((s.width, s.height), (1920, 1080));
        let s = buffer_size(1000);
        assert_eq!(s.width % 32, 0);
        assert_eq!(s.width * 9, s.height * 16);
        assert_eq!(s.height % 2, 0);
        assert_eq!(buffer_size(1).width, 640);
        assert_eq!(buffer_size(100_000).width, 3840);
    }

    #[test]
    fn the_video_is_fitted_and_centred() {
        let wide = Rect {
            x: 0,
            y: 0,
            width: 2000,
            height: 900,
        };
        assert_eq!(
            fit(wide),
            Rect {
                x: 200,
                y: 0,
                width: 1600,
                height: 900
            }
        );
        let tall = Rect {
            x: 10,
            y: 10,
            width: 360,
            height: 600,
        };
        assert_eq!(
            fit(tall),
            Rect {
                x: 10,
                y: 209,
                width: 360,
                height: 202
            }
        );
        assert!(fit(Rect::default()).is_empty());
    }
}
