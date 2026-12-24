<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0033: The player helper's FFI is unsafe code in one crate

- **Status:** Accepted: the maintainer's decision, 2026-12-23, under the
  owner's M4 delegation. The owner reviews it with the pull request.
- **Date:** 2026-12-23
- **Type:** Two-way door. The `unsafe` code is one folder
  (`crates/render/src/ffi/`) behind safe types; swapping it for binding
  crates or `dlopen` changes that folder only.

## Context

The owner chose, for M4, a sandboxed helper process that runs libmpv
headless and hands frames to Teno as dmabufs (ADR 0031; the M4 plan's
option 2b). Spikes S5a and S5f proved the path on NVIDIA: libmpv's OpenGL
render API on a surfaceless EGL device context, zero-copy NVDEC, textures
exported with `EGL_MESA_image_dma_buf_export`, a native fence per frame,
and M3's flag set applied to libmpv.

All of that is C: libmpv, EGL (with GL looked up through it) and GBM. The
workspace forbids `unsafe` code (`unsafe_code = "forbid"`,
`docs/process.md`), and ADR 0031 keeps Teno's own process free of it.

## Criteria

These were set before the options were compared.

1. **None of it in Teno's process.** libmpv, EGL and GBM are linked only
   by the helper, which holds no secret (ADR 0031).
2. **`unsafe` confined**: small modules behind safe types, each block
   saying why it is sound, nothing unsafe anywhere else.
3. **CI builds, lints and tests what it can** without a GPU.
4. **Small to maintain** across libmpv, Mesa and driver updates.
5. **No new dependency or licence.**

## Alternatives

- **Do nothing**: keep M3's mpv window. The owner has already chosen the
  helper; this would undo that decision.
- **The FFI inside the `player` crate.** `player` is linked into Teno, so
  libmpv would be too. Fails criterion 1.
- **Binding crates** (for libmpv, EGL, GBM and GL). Each adds a
  dependency and unsafe code of its own that would be reviewed anyway,
  and the surface is small: about sixty entry points, each checked
  against its header. Fails criterion 5. Not evaluated crate by crate.
- **`dlopen` at run time.** CI would need no libraries, but every libmpv
  and GBM symbol would become a cast from a pointer (more `unsafe`), and
  it needs a loader crate (criterion 5). A helper that cannot find
  libmpv fails to start either way, and Teno sees that as the helper
  exiting.
- **Linking behind a cargo feature, off in CI.** CI would not compile or
  lint the FFI at all. Fails criterion 3.
- **One crate, `render`, linked as in the spike, `unsafe` only in its
  `src/ffi/` modules** (chosen).

## Decision

- **The crate.** `crates/render` holds the helper's render core: the
  libmpv core and render API, the EGL device display and contexts,
  native fences, GBM, and the buffer pool. Only the helper may depend
  on it.
  - The name follows the workspace: one plain word for what the crate
    does (`player`, `reader`, `torrent`). The helper's binary, the frame
    protocol and the sandbox are other crates.
- **Lints.** `unsafe_code = "deny"`, not `forbid`, so that the modules
  of `src/ffi/`, and only those, can say `#![allow(unsafe_code)]`
  (checked by `scripts/unsafe-policy.sh`).
  `clippy::undocumented_unsafe_blocks` is on, so every block carries a
  `SAFETY:` comment. Cargo cannot inherit the workspace lints and change
  one, so the crate repeats them.
- **Declarations by hand** (`src/ffi/sys.rs`), from the system headers,
  limited to what libmpv client API 2.2 (mpv 0.37, on CI's Ubuntu 24.04)
  has. GL and the EGL extensions are looked up through
  `eglGetProcAddress`.
- **Linking.** libmpv, libEGL and libgbm by name. CI's test job installs
  `libmpv-dev`, `libegl-dev` and `libgbm-dev`; clippy and doc only check,
  so they need nothing. The GPU tests are `#[ignore]`d and run by hand
  (`crates/render/src/ffi/gpu_tests.rs`). The libmpv tests, and every
  test of the pure logic, run in CI.
- **Each FFI module documents its own safety model.** The main rules:
  - EGL and GL objects are `!Send` and hold an `Rc` to what must outlive
    them.
  - A process-wide registry stops two `Display`s from sharing one EGL
    display, so neither can terminate it under the other.
  - The mpv core is freed only after its render context.
  - The update callback dereferences nothing.

## Consequences

- `docs/process.md` names `render` as the crate allowed to lift the
  unsafe-code rule.
- One more package set in the CI test job.
- libmpv on CI (0.37) is older than here (0.42). A call to an entry
  point newer than client API 2.2 fails the link of CI's test job; a
  declaration that nothing calls does not, so keeping the declarations to
  2.2 is a review rule.
- `scripts/unsafe-policy.sh`, run in CI's fmt job, fails on unsafe code
  or `allow(unsafe_code)` anywhere under `crates/` but
  `crates/render/src/ffi/`, and on a crate manifest other than render's
  that touches the `unsafe_code` lint.
- Nothing yet stops another crate from depending on `render`; review
  does. A CI check (`cargo tree -i render` lists only the helper) is
  cheap to add once the helper crate exists.

## What would reopen it

- libmpv gains a Vulkan render API, or the helper moves to another
  graphics API.
- A maintained binding crate that covers dmabuf export and native
  fences, and that removes more `unsafe` than it adds.
- Teno's own process needing any of these libraries.
