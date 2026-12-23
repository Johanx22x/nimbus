<!--
SPDX-FileCopyrightText: 2026 The Teno contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0032: The player helper's frames use a fixed binary protocol, and Teno checks every frame before the compositor sees it

- **Status:** Accepted. The maintainer decided on 2026-12-23, within
  the M4 plan the owner approved (a sandboxed helper renders into
  dmabufs, ADR 0031).
- **Date:** 2026-12-23
- **Type:** The wire format is a two-way door: it is versioned, and
  both ends ship together in one release. Validating on Teno's side is
  close to a one-way door: a design that trusts the helper would give
  up what the sandbox buys.

## Context

In M4 a sandboxed helper process runs libmpv headless, renders each
frame into a dmabuf and sends it to Teno over a socketpair. Teno
attaches the buffer to a Wayland subsurface on **GPUI's own
connection**, so that GPUI can draw over the video
(`m4-player-isolation.md`, outside the repo, option 2b).

The helper parses hostile media, so Teno must treat it as taken over
(ADR 0031). Its secrets are out of reach; what it can still attack is
Teno's availability:

- In `linux-dmabuf-v1`, bad buffer parameters may be fatal protocol
  errors. A fatal error closes the connection, and with it the window
  and Teno.
- Spike S5d (`docs/spikes/s5d.md`) measured it on niri 26.04: every
  such error the helper could cause **was** fatal, even with the
  asynchronous `create`.
- `create_immed` turns every import failure into the fatal
  `invalid_wl_buffer`.
- Some failures are knowable only by the driver.

The same spike also took the owner's compositor down with buffers
that were all legal. So validation narrows the risk; it cannot remove
it.

## Criteria

These were set before the options were compared.

1. **No input from the helper can end Teno's Wayland connection** with
   a `linux-dmabuf-v1`, `wl_surface` or `wp_viewport` protocol error.
2. **Small surface in Teno**: what Teno parses from the helper is
   small, fixed and fuzzable.
3. **No `unsafe`** in the new code.
4. **Testable without a GPU or a compositor**, so CI checks it.
5. **Room to grow**: fences, pacing data and syncobj for S5b and S5e,
   without a format that can be misread.
6. **Little to maintain.**

## Alternatives

### For the protocol

- **Do nothing; keep M3's mpv in its own window** (ADR 0022). Teno
  parses nothing new. Rejected for M4: no picture in the layout. It
  stays the fallback.
- **JSON, like mpv's IPC.** Rejected:
  - fails 2: a parser for nested, variable-length text;
  - more than one encoding for the same message (whitespace, key order,
    numbers as floats).
- **A general schema format** (Cap'n Proto, protobuf, FlatBuffers).
  Rejected:
  - fails 2 and 6: a code generator and a variable-length decoder for
    about ten messages;
  - unknown fields are skipped by design, the opposite of what Teno
    wants from a hostile peer.
- **Wayland's own wire format, with the helper as a client of a small
  compositor inside Teno** (option 2c). Rejected: Teno would host a
  whole protocol server for a hostile client (fails 2), and forwarding
  dmabufs needs the same validation anyway.
- **One fixed-size binary message per kind, versioned, little-endian,
  parsed strictly.** Chosen. It meets 2 and 4, and 5 through the
  version field and the reserved bytes.

### For where validation happens

- **Trust the helper; let the compositor reject bad buffers.** Fails 1:
  the compositor's rejection is the fatal error.
- **Validate in the helper.** It is the untrusted party, so this is the
  same as trusting it. Rejected.
- **A broker process between the helper and Teno, with its own Wayland
  connection.** Rejected: a subsurface must live on the same
  connection as its parent, so the broker cannot attach to GPUI's
  window, and a second toplevel is option 3 again.
- **Validate in Teno, from what Teno measures itself.** Chosen. The fd
  facts come from Teno's own `fstatfs` and `lseek`, and the pairs from
  the compositor's feedback; the helper's claims are only checked.

## Decision

### The crate

`crates/frame`, named `frame` like the other crates: one lowercase
noun for what it is about, with no product prefix (ADR 0003). Both
Teno and the helper binary depend on it. It forbids `unsafe` code,
and only one module makes system calls:

- **`wire`**: the messages and their exact byte layout, which is
  documented in the module.
- **`validate`**: S5d's rules behind one function. It returns a
  `ValidatedFrame` or a `Reject`.
- **`channel`**: the socketpair and fd passing.

### The messages

Each message is one `SOCK_SEQPACKET` datagram: a 16-byte header
(magic, version, kind, length, reserved), then a body of a size fixed
for each kind.

- **Teno to the helper**:
  - hello, with the range of versions Teno speaks;
  - the size wanted, with a serial;
  - the format and modifier pairs to allocate in, with the main
    device: the feedback's main-device tranches intersected with the
    allow-list, so exactly what the validator accepts;
  - frame released;
  - shutdown.
- **The helper to Teno**:
  - hello, with the version picked and the pool size (1 to 4);
  - frame ready, with one fd per plane: slot, size, fourcc, one
    modifier, up to four planes as {offset, stride}, and the
    presentation time and duration S5e will need;
  - pool reset, acknowledging a size serial;
  - errors, with a code from a closed list.

Parsing is strict, so that a message has exactly one meaning and a
future version is never misread as this one:

- the size must be exactly the kind's, and the length field must agree:
  no trailing bytes;
- reserved bytes and unused entries must be zero;
- an unknown magic, version, kind or error code is an error.

The two directions use disjoint kinds, so a message sent back the way
it came does not parse. Both hellos keep their layout in every future
version, so peers of different versions can always negotiate. Any
parse error ends the helper session.

What a frame **cannot** express matters as much: plane indices,
per-plane modifiers, protocol flags and a second `create`. Teno
generates those. That removes `plane_idx`, `plane_set`, the v5
modifier mismatch and `already_used` from the helper's reach.

### The validator

The rules are S5d's, in that order:

- the bound interface is v4 or later;
- no `MSG_CTRUNC`, and exactly one fd per plane;
- the slot is in the pool;
- the format is one of eight single-plane 32-bit formats, with one
  plane;
- the modifier is on an allow-list that fixes its padded footprint:
  `LINEAR`, NVIDIA block-linear with 8-row GOBs, Intel X/Y/4-tiled;
- the pair is advertised on the main device;
- the size is 1 to 8192 each way, and the one Teno asked for (the
  viewport depends on it);
- for each plane:
  - a dmabuf by filesystem magic, with a size from `lseek`;
  - the stride covers a row and is aligned to the tile width;
  - the offset is allowed and aligned;
  - `offset + stride * height` fits a `u32`;
  - the padded footprint fits the buffer.

`ValidatedFrame` has private fields, and `validate` is its only
constructor. It owns the fds it checked. So the importer, which takes
a `ValidatedFrame` by value, can neither be handed an unchecked frame
nor import an fd other than the one checked, and one frame makes one
params object.

### The importer's rules (for the code that uses this crate)

- **`create`, never `create_immed`**. A `failed` event drops the slot
  and tells the helper. After a few failures, fall back to M3's
  window.
- Geometry comes from the validated size, never from the helper.
- A `Reject` drops the frame and frees the slot. Repeated rejects end
  the session.

### The channel

- `SOCK_SEQPACKET` keeps message boundaries.
- The receive buffer is one byte longer than the longest message. The
  control buffer has room for four fds.
- `MSG_TRUNC` or `MSG_CTRUNC` is an error that ends the session.
- Received fds are close-on-exec from the start (`MSG_CMSG_CLOEXEC`),
  and each becomes an `OwnedFd` before anything else is checked.
- A message must bring exactly the fds it carries.
- Sends use `MSG_NOSIGNAL`.
- Everything goes through rustix 1's safe API, the version already in
  the tree.

## Consequences

- Teno's new attack surface from the helper is about ten fixed-size
  messages and up to four fds a frame.
- What validation cannot stop, from s5d.md:
  - a compositor or driver crash from a legal buffer;
  - garbage pictures from a misdescribed but in-bounds buffer;
  - tearing without explicit sync;
  - imports failing after the feedback changes.
- The modifier allow-list must grow by hand when a target GPU needs a
  new layout: compressed Intel or AMD layouts are rejected until their
  footprint is written down here.
- The validator is stricter than niri, on purpose. A pair that niri
  imports without advertising it is still rejected, because another
  compositor may follow the spec and kill the connection.
- Every frame carries its fds again. Importing each pool buffer once
  and recognising it later is the importer's concern (S5b).

## What would reopen it

- S5b or S5e needing a fence fd per frame, or syncobj points: a new
  message version, or a new kind.
- A compositor whose fatal errors the validator does not cover. Only
  niri has been measured.
- Restricting buffers to the main device's exporter (s5d.md,
  "Incident"), if that turns out to be needed.
- A target GPU whose buffers use a modifier off the allow-list.

## Implementation notes

- 2026-12-23 (`crates/frame`):
  - unit tests for every parse error and every reject reason, at each
    boundary;
  - property tests: the parsers never panic, every message round-trips
    and anything that parses re-encodes byte for byte; every accepted
    frame meets an independent oracle written from the spec and
    smithay. The run fails below 0.5 % accepted, so it cannot pass on
    nothing;
  - socketpair tests with memfds standing in for dmabufs;
  - `cargo mutants` on the crate.
- Not checked yet: the crate against a real compositor. Teno has no
  importer yet (S5b), and live import tests run only in a nested,
  throwaway compositor, never on the owner's session.
