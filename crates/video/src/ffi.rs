// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The crate's only `unsafe` code (ADR 0035): a connection of our own on
//! GPUI's `wl_display`, and a proxy for GPUI's `wl_surface`, from the
//! raw handles GPUI's window gives (spike S2).
//!
//! # Safety model
//!
//! Both calls borrow C objects that GPUI owns:
//!
//! - `Backend::from_foreign_display` needs the `wl_display` to stay
//!   connected for as long as the backend and its clones exist (its
//!   drop destroys its proxies and event queue on that display). GPUI
//!   disconnects only when its own Wayland client goes, at the end of
//!   the app. [`crate::VideoSurface::shutdown`] drops every clone of the
//!   connection and every object made on it, and the app calls it when
//!   the window closes and when the app quits, before GPUI's client
//!   goes.
//! - `ObjectId::from_ptr` needs the `wl_surface` proxy to stay valid for
//!   as long as the id is used. The parent surface is used only from the
//!   window's own drawing (`place`, `painted`, on GPUI's thread), when
//!   the window is alive, and never after `shutdown`.
//!
//! The interface check of `from_ptr` refuses a pointer that is not a
//! `wl_surface`; anything but a Wayland window or display is refused
//! before any pointer is used.

#![allow(
    unsafe_code,
    reason = "the module ADR 0035 allows; each block says why it is sound"
)]

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};

use crate::AttachError;

/// GPUI's display, as a connection of our own, and GPUI's surface on it.
pub(crate) struct Foreign {
    pub(crate) conn: Connection,
    pub(crate) parent: WlSurface,
}

/// Borrows `window`'s Wayland display and surface. See the module's
/// safety model for what the caller then owes.
pub(crate) fn borrow<W: HasWindowHandle + HasDisplayHandle>(
    window: &W,
) -> Result<Foreign, AttachError> {
    let display = match window
        .display_handle()
        .map_err(|_| AttachError::NotWayland)?
        .as_raw()
    {
        RawDisplayHandle::Wayland(h) => h.display,
        _ => return Err(AttachError::NotWayland),
    };
    let surface = match window
        .window_handle()
        .map_err(|_| AttachError::NotWayland)?
        .as_raw()
    {
        RawWindowHandle::Wayland(h) => h.surface,
        _ => return Err(AttachError::NotWayland),
    };
    // SAFETY: `display` is GPUI's live `wl_display` (the handle is
    // borrowed from the window, so the connection exists now), and the
    // module's safety model keeps it connected for as long as this
    // backend and its clones exist.
    let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    // SAFETY: `surface` is the window's live `wl_surface` proxy, on the
    // display above; `from_ptr` checks its interface, and the module's
    // safety model uses the id only while the window is alive.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) }
        .map_err(|_| AttachError::NotWayland)?;
    let parent = WlSurface::from_id(&conn, id).map_err(|_| AttachError::NotWayland)?;
    Ok(Foreign { conn, parent })
}
