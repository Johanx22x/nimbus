// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Why the helper's frame session ended: part of the [`crate::Player`]
//! contract ([`crate::PlayerEvent::FramesEnded`]) on every platform,
//! though only Linux has a helper (`frames`).

use frame::ErrorCode;
use frame::session::SessionError;

/// Why a frame session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionEnd {
    /// The socket closed: the helper exited, or was stopped.
    Closed,
    /// The helper's hello was not one Nimbus speaks, or came out of
    /// order.
    Protocol,
    /// The socket failed, or a message did not parse.
    Channel,
    /// The frame crate's session ended it (too many rejects, a frame
    /// before any size, a serial not asked for).
    Session(SessionError),
    /// The helper reported an error.
    Helper(ErrorCode),
    /// The helper did not answer the hello in time.
    NoAnswer,
    /// Nimbus stopped it (`frames::Stopper::stop`).
    Stopped,
}
