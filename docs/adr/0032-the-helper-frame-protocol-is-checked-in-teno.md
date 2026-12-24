<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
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
- **`session`**: the state of one helper session that a single frame
  cannot show: slots, serials, pinned buffers, a reject cap.
- **`channel`**: the socketpair and fd passing, and the facts Teno
  gathers about each fd from `/proc` and the main device's driver
  from `/sys`.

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
  - frame released, echoing the frame's sequence;
  - shutdown;
  - frame presented (version 2, spike S5e): the frame's pool serial,
    slot and sequence and its fate, which is one of:
    - presented, with the time on `CLOCK_MONOTONIC`;
    - discarded;
    - not shown.

    There is one per accepted frame of the current pool, for the
    helper's A/V sync.
- **The helper to Teno**:
  - hello, with the version picked and the pool size (1 to 4);
  - frame ready, with one fd per plane: slot, size, fourcc, one
    modifier, up to four planes as {offset, stride}, the presentation
    time (mpv's target time on `CLOCK_MONOTONIC` since version 2), a
    duration (0, unknown) and a sequence (u64, increasing from frame
    to frame within a pool);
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
version, and a hello parses whatever version its header says, so
peers of different versions can always negotiate: the reader judges
the versions in the body, and Teno ends a session whose helper picked
another version as a protocol error. Any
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
  - a dmabuf by filesystem magic, exported by the main device's driver
    (below), with a size from `lseek` and an identity from `fstat`;
  - the stride covers a row and is aligned to the tile width;
  - the offset is allowed and aligned;
  - `offset + stride * height` fits a `u32`;
  - the padded footprint fits the buffer.

`ValidatedFrame` has private fields, and `validate` is its only
constructor. It owns the fds it checked. So the importer, which takes
a `ValidatedFrame` by value, can neither be handed an unchecked frame
nor import an fd other than the one checked, and one frame makes one
params object. The fd facts (`FdFacts`, `ReceivedFd`) have private
fields too: only the channel builds them, and tests through the
crate's `testing` feature. A `ValidatedFrame` also carries the size
serial it was validated under, so a frame of an earlier pool is
recognised as stale and dropped. The pacing hints come out clamped:
a presentation time at most 1 s ahead, a duration of at most 10 s.

### Only the main GPU's buffers (the S5d incident)

In S5d the compositor aborted inside the Intel driver after the probe
had handed it buffers from the Intel GPU and udmabufs. Each was a
legal request; the crash is outside what validation can prevent. So
Teno narrows what it forwards to what the helper legitimately makes:
buffers of the compositor's main device. Two layers:

1. **The sandbox** (ADR 0031, the helper's profile, being built
   separately): the helper gets the main device's render node and no
   other, so it cannot allocate on another GPU at all. The profile
   must not give it `/dev/udmabuf` either.
2. **The exporter check** here: each dmabuf's `exp_name` from
   `/proc/self/fdinfo` must be the one the main device's driver
   exports. The driver is read from `/sys/dev/char/<maj>:<min>/device/
   driver` and mapped by `validate::exporter_for_driver`.

Measured on 2026-12-23 (kernel 7.3.8, NVIDIA 620.85.02;
`crates/frame/tests/live_dmabuf.py` with the ignored `live_dmabuf`
test, GBM on renderD128 only):

- a GBM buffer on the NVIDIA render node: `exp_name` `drm`, link
  `/dmabuf:`, filesystem magic `DMA_BUF_MAGIC`;
- a udmabuf: `exp_name` `udmabuf`, the same link and magic;
- S5d: Intel GBM buffers say `i915`.

`drm` is the DRM core's generic PRIME export, which other drivers
share (nouveau, virtio-gpu, vgem). On an NVIDIA main device the check
therefore refuses Intel buffers and udmabufs, but not a buffer of
another generic-export driver; that one is left to layer 1. Drivers
not measured yet (amdgpu, xe, nouveau) fail closed: no frame is
accepted, and Teno falls back to M3's window. Each needs a
measurement before it is added.

**udmabufs are refused**, always. A udmabuf is never the main
device's export, the helper renders on the GPU and has no use for
one, and udmabufs were among the buffers of the incident. Allowing
them would also let the helper hand the compositor CPU memory it can
keep writing to.

### The session

`Session` judges each frame against what came before:

- a slot is free or held; a frame for a held slot is rejected, so at
  most `pool_slots` imports are in flight;
- Teno sends one size request at a time and keeps only the latest
  size wanted until the answer; a pool reset is accepted only with
  the serial of the last request sent, and frees and unpins every
  slot;
- the first frame of a slot after a reset pins the slot to its
  dmabuf's identity (`st_dev`, `st_ino`); another buffer is rejected
  until the next reset;
- a frame's sequence must be above the slot's last accepted one in the
  pool, and a release frees the slot only when its sequence is that of
  the frame the slot holds: a late duplicate release is stale and
  frees nothing (agreed with the render crate's review, PR #62);
- one frame-presented report per frame accepted in the current pool:
  a report goes out only for a frame the slot was handed in this pool
  and that has had none yet. Each slot remembers its four latest
  unreported frames (a report may come after the buffer's release);
  an older one is forgotten (`Session::presented`);
- more than 8 rejects within a second end the session.

### The importer's rules (for the code that uses this crate)

- **`create`, never `create_immed`**. A `failed` event drops the slot
  and tells the helper. After a few failures, fall back to M3's
  window.
- Geometry comes from the validated size, never from the helper. Set
  only the viewport's **destination**, never a source rectangle: a
  source outside the buffer is the fatal `wp_viewport.out_of_buffer`,
  and with no source the buffer's own size is used, whatever it is.
- Drop frames that are no longer current (`Session::is_current`).
- A `Reject` drops the frame and frees the slot. Repeated rejects end
  the session.
- Report every frame's `wp_presentation` feedback through its
  `FramePresentation` (`player::frames`): presented (time on
  `CLOCK_MONOTONIC`), discarded, or dropped for a frame never
  committed.

### The channel

- `SOCK_SEQPACKET` keeps message boundaries.
- The receive buffer is one byte longer than the longest message. The
  control buffer has room for four fds.
- `MSG_TRUNC` or `MSG_CTRUNC` is an error that ends the session.
- Received fds are close-on-exec from the start (`MSG_CMSG_CLOEXEC`),
  and each becomes an `OwnedFd` before anything else is checked.
- A message must bring exactly the fds it carries.
- Sends use `MSG_NOSIGNAL`.
- Teno's end is non-blocking. A send that would block means the helper
  stopped reading, and ends the session; Teno never waits on it.
- An fd is measured (`fstatfs`, `lseek`, `fstat`, `fdinfo`) only if its
  `/proc/self/fd` link starts with `/dmabuf:`. An fd on FUSE or a
  network file system could make `fstatfs` block for as long as its
  server likes. The link check is the code's defence; the sandbox's is
  that the helper has **no FUSE device, no user namespaces** (with
  which it could mount its own FUSE file system) **and no network file
  systems**. The helper profile of ADR 0031 must keep all three out.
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
  and recognising it later is the importer's concern (S5b); the
  session's pinned identity is what lets it do so safely.
- **A fence that never signals** is not handled here. When S5b adds an
  acquire fence per frame, a helper could send one that never signals
  and leave the compositor, or Teno if it waits, holding the frame. S5b
  measures what niri does with one; Teno must never wait on a fence
  without a deadline.

## What would reopen it

- S5b or S5e needing a fence fd per frame, or syncobj points: a new
  message version, or a new kind.
- A compositor whose fatal errors the validator does not cover. Only
  niri has been measured.
- A main device whose driver has not been measured: add its exporter
  name after measuring it.
- A way to tell the main GPU's own generic `drm` exports from another
  generic-export driver's, if layer 1 turns out not to be enough.
- A target GPU whose buffers use a modifier off the allow-list.

## Implementation notes

- 2026-12-23, version 2 (spike S5e, `docs/spikes/s5e.md`):
  - FramePresented (0x0006, 48 bytes: slot, fate, sequence, time,
    reserved, serial). Only a presented frame may carry a time; any
    other fate with one is a parse error, like an unknown fate. The
    serial lets the helper drop a report that crossed a pool reset
    (sequences start again with each pool).
  - The output's refresh is not sent: nothing in the helper uses it,
    and the less Teno tells the helper about the output the better.
    Display-sync modes would need it (a new version).
  - Hellos parse at any version (above).
  - FrameReady's `pts_ns` carries mpv's target time on
    `CLOCK_MONOTONIC`; still only a hint, clamped as before.
  - Version 1 is no longer spoken (`choose_version` picks 2 or
    nothing): Teno and the helper ship from one tree.
  - Rejected: putting the fate in FrameReleased. The compositor
    releases a buffer when the next one replaces it, after its
    presentation, and a release that waited for the feedback would hold
    the slot longer.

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
- 2026-12-23, after the security review (PR #63): the exporter check,
  the `/dmabuf:` link check, the non-blocking end, `Session`, the
  serial in `ValidatedFrame`, private fd facts, clamped hints, bits
  26 and 27 of NVIDIA modifiers. Each has a test that fails without
  it; a test counts `/proc/self/fd` to show that every error path
  closes the fds it received. The live test checked real dmabufs'
  facts as measured above.
- Not checked yet: the crate against a real compositor. Teno has no
  importer yet (S5b), and live import tests run only in a nested,
  throwaway compositor, never on the owner's session.
