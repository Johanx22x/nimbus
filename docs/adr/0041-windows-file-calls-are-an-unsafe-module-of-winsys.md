<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# ADR-0041: Windows file calls are an unsafe module of `winsys`

- **Status:** Accepted: the owner's beta decision 8 (Win32 `unsafe` code
  only in `crates/winsys`), 2026-12-24. The owner reviews it with the
  pull request.
- **Date:** 2026-12-24
- **Type:** Two-way door. Callers reach the calls through the `platform`
  crate, so a safe crate can replace a call without touching them.

## Context

ADR 0039 (the player's Windows port, PR #93) makes `crates/winsys`, the
one crate where Win32 `unsafe` code may live, with its calls in
`src/ffi.rs`. The library, downloads and reader on Windows need a few
more file-system calls that std does not make there and no safe crate
in the tree wraps:

- the free space on a volume (`statvfs` on Unix);
- a rename that never replaces what is at its target, an empty folder
  included (`renameat2` with `RENAME_NOREPLACE`). `std::fs::rename` asks
  Windows to replace;
- a file's volume and index, and its change time (`dev`, `ino`, `ctime`),
  so the verified-pieces records survive a restart (`torrent::verified`);
- a file's owner and access list, so the engine refuses a root that is
  not the user's or is open to others (S3 finding 15), as it checks the
  uid and mode on Unix;
- a folder made private to the user (`mkdir` with mode `0700`).

Each is a Win32 call, and every Win32 call is `unsafe`. What std does
offer is used as it is: `FileExt::seek_read`,
`OpenOptionsExt::custom_flags` with `FILE_FLAG_OPEN_REPARSE_POINT` and
`FILE_FLAG_BACKUP_SEMANTICS`, `share_mode`,
`MetadataExt::file_attributes`, and std's own reparse-tag reading behind
`FileType::is_symlink`.

## Criteria

These were set before the options were compared.

1. **The `unsafe` code is as small as it can be**, in named modules,
   each block saying why it is sound, and `scripts/unsafe-policy.sh`
   allows those modules and no other place.
2. **The crates that use the calls keep `unsafe_code = "forbid"`.**
3. **No new dependency in the tree**, at the versions already locked.
4. **Linux is unchanged**: the crate is empty there.
5. **Each call can be tested on its own**, on the Windows CI runner.

## Alternatives

- **Do nothing**: the stubs of PR #88 stay. Every download fails its
  space check, moves between roots fail, and every start checks every
  piece again. Fails the beta.
- **Safe crates where they exist.** `fs4` (free space) and `same-file`
  (file identity) are safe; `fs4` is not in the tree, and `same-file`
  compares files but does not give the values a record stores. Neither
  covers the rename, the owner or the access list, so `unsafe` code is
  needed anyway. Fails criterion 3 for little gain.
- **A module in `platform`.** `platform` is used by most crates; lifting
  its lint would put `unsafe` within reach of every change to it. Fails
  criterion 1.
- **The same calls in `winsys/src/ffi.rs`** (ADR 0039's module). One
  module for everything, but the two branches were written at the same
  time, and the file calls share nothing with the job and the pipe.
- **A second module, `winsys/src/fs.rs`** (chosen), listed by name in
  `scripts/unsafe-policy.sh`. When both branches are in, its owner and
  SID code and ADR 0039's `file_security` and `current_user_sid` cover
  the same ground and should be folded into one.

## Decision

- **The module.** `crates/winsys/src/fs.rs`, Windows only, holds the
  file-system calls, through `windows-sys` 0.61.2 (already locked):
  - `free_bytes`: `GetDiskFreeSpaceExW`, the bytes free to the caller.
  - `move_noreplace`: `MoveFileExW` with no flag. A taken name (a file,
    a folder, a link) fails with `AlreadyExists`, another volume with
    `CrossesDevices`, and nothing is ever copied by it.
  - `identity`: `GetFileInformationByHandle` (volume serial, file index,
    size) and `GetFileInformationByHandleEx(FileBasicInfo)` (last write
    and change times).
  - `access`: `GetSecurityInfo` for the owner and the access list.
    *Owned by me*: the owner SID is the token's user, or the token's
    default owner (the Administrators group when elevated). *Open to
    others*: there is no list (which grants everyone everything), or an
    allow entry grants any right to a SID other than the user, the
    default owner, `SYSTEM`, Administrators and `OWNER RIGHTS`.
    `CREATOR OWNER` is accepted only in an inherit-only entry, where it
    stands for whoever makes a file inside: us, since nobody else may.
    Entries that only pass on to children count, since a file made
    later would get them. Object and compound allow entries are not
    parsed and count as open. Deny, audit and label entries are ignored.
    That is Unix's `uid == getuid() && mode & 0o077 == 0`, with root's
    counterparts allowed.
  - `create_private_dir`: `CreateDirectoryW` with the descriptor
    `O:<user>D:P(A;OICI;FA;;;<user>)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`:
    owned by the user, protected from the parent's list, full control to
    the user, `SYSTEM` and Administrators, inherited by what is made
    inside.
  - Paths of plain names on a drive or a share get the `\\?\` prefix, so
    they are neither cut at `MAX_PATH` nor rewritten.
- **Lints.** As ADR 0039 sets for the crate: `unsafe_code = "deny"`,
  only the listed modules allow it, `clippy::undocumented_unsafe_blocks`
  on, `unsafe_op_in_unsafe_fn` denied. The policy script lists
  `crates/winsys/src/fs.rs` by name.
- **The safety model.** Every call takes a `&Path` or a `&File` that
  std owns, so no handle is used after it is closed. Buffers the system
  allocates (`LocalAlloc`: descriptors, SID strings) are freed by one
  guard on every path. Token buffers are `Vec<u64>`, aligned for every
  token structure. Access-list entries are read with `read_unaligned`.
- **Callers.** Only `platform` depends on `winsys`. It adds the safe
  parts: opens that refuse links (`FILE_FLAG_OPEN_REPARSE_POINT`, then
  `is_symlink`; any other reparse point opened again through its filter
  and kept only if it is the same file), folders held without
  `FILE_SHARE_DELETE` so they cannot be renamed or replaced while used,
  and `platform::at`, the folder-relative calls placement makes.

## What is weaker on Windows

Recorded where each one lives, and here:

- **File stamps.** The change time can be set back by anyone who may
  write a file's attributes. A write followed by restoring both times
  is not seen by a verified-pieces record. A record still decides
  nothing the player gets: the stream server hashes every piece it
  serves, and librqbit samples the claimed pieces.
- **Placement.** Win32 has no calls relative to a folder handle. The
  folders are held instead, from the downloads folder down, so they
  cannot be renamed or swapped for a link while placement works in
  them. The downloads folder is resolved to its canonical path once,
  and the folders above it are not held. There is no block clone (ReFS
  has one; not done), so a placed file is a copy of its bytes. Folder
  syncs do nothing (`platform::fs::sync_dir`).
- **Renames of folders.** Windows refuses to rename a folder with a
  file open in it. A move between roots then fails, and the torrent
  stays where it was.

## Consequences

- `docs/process.md` names `winsys` and this module (ADR 0039 names the
  crate's other one).
- `docs/third-party.md` lists `windows-sys`.
- The `windows-check` CI job runs the tests of `winsys`, `platform`,
  `torrent` and `reader` on Windows (not required, as the job is).

## What would reopen it

- std gains a no-replace rename, a file identity or an owner check
  (`windows_by_handle` is unstable today): the module's calls go.
- A safe crate in the tree covers the access list and the rename.
