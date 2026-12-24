// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The frame protocol between Nimbus and the player helper (ADR 0032).
//!
//! The helper is a sandboxed process that runs libmpv headless, renders
//! each video frame into a dmabuf and hands it to Nimbus over a
//! `SOCK_SEQPACKET` socketpair (ADR 0031, docs/spikes/s5d.md). Nimbus
//! attaches the buffer to a Wayland subsurface **on its own Wayland
//! connection**, the one GPUI draws the whole window on.
//!
//! # The threat: the helper is untrusted
//!
//! The helper parses hostile media: demuxers, decoders and subtitle
//! renderers run there so that they do not run in the process that
//! holds the tracker token and the feed keys. So Nimbus must assume the
//! helper has been taken over and sends whatever it likes: any bytes,
//! any number of fds of any kind, any rate.
//!
//! Secrets are not what is at stake here; the sandbox keeps them out of
//! reach. Availability is. `linux-dmabuf-v1` lets the compositor answer
//! bad buffer parameters with a **fatal protocol error**, which closes
//! the whole connection, and GPUI's window and Nimbus with it. S5d
//! measured that every such error the helper could cause is fatal on
//! niri, even with the asynchronous `create`. So nothing the helper
//! says reaches a Wayland request until Nimbus has checked it:
//!
//! - [`wire`] parses messages strictly: fixed sizes, little-endian,
//!   every reserved byte zero, no trailing bytes, unknown versions and
//!   kinds rejected. A message has exactly one meaning, and what it
//!   cannot express (plane indices, per-plane modifiers, protocol flags,
//!   a second `create`) the helper cannot get wrong.
//! - [`validate`](mod@validate) decides, from the parsed frame, facts Nimbus gathers
//!   about the fds itself and the compositor's feedback, whether the
//!   buffer is one the compositor can take without a protocol error. Its
//!   output, [`ValidatedFrame`], cannot be built any other way, so the
//!   importer cannot be handed an unchecked frame. It also requires
//!   the buffer to come from the compositor's main GPU, by its exporter.
//! - [`session`] judges each frame against what came before: slots the
//!   compositor holds, the size serial, the buffer pinned to each slot,
//!   and a cap on how often the helper is refused.
//! - [`channel`] moves the bytes and fds, and gathers the facts about
//!   each fd. Nimbus's end never blocks: a helper that stops reading ends
//!   the session. Truncated data or fds end it too, every received fd
//!   is close-on-exec from the start, and a message must bring exactly
//!   the fds it carries.
//!
//! What remains outside any client's control (a driver or compositor
//! crash from a legal buffer, garbage pictures from a misdescribed but
//! in-bounds buffer) is listed in s5d.md, "What remains a risk".
//!
//! # No I/O in the core
//!
//! [`wire`], [`validate`](mod@validate) and [`session`] are pure: they
//! take bytes, facts and the time, and return values, so they are
//! fuzzed and mutation-tested without a socket or a GPU. Only
//! [`channel`] makes system calls and reads `/proc` and `/sys`, all
//! through rustix's safe API and `std`.

#![forbid(unsafe_code)]

#[cfg(unix)]
pub mod channel;
pub mod session;
pub mod validate;
pub mod wire;

pub use session::{Session, SessionError};
pub use validate::{
    FdFacts, Feedback, FileId, ReceivedFd, Reject, Request, Tranche, ValidPlane, ValidatedFrame,
    validate,
};
pub use wire::{
    ErrorCode, Fate, FormatList, FormatPair, FrameReady, ParseError, Plane, Size, ToApp, ToHelper,
};
