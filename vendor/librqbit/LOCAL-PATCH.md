# librqbit 9.1.0, as patched for Nimbus

This folder is `librqbit` 9.1.0 as published on crates.io (upstream
commit `4309d38769ef93f6ee4f01a1ab147009a197fa8f`, path `crates/librqbit`,
per the registry's `.cargo_vcs_info.json`), Apache-2.0, with the changes
below. Both workspaces use it through `[patch.crates-io]` (`Cargo.toml`,
`fuzz/Cargo.toml`). Why: the M3 plan's PR 12, measured in
`crates/torrent/tests/engine_start.rs`. Nimbus's side:
`crates/torrent/src/verified.rs`.

## Why

librqbit hashes every selected piece on disk each time a torrent is
handed to it, at most three torrents at a time. For anime-sized
torrents that is tens of seconds after every start (7.3 GiB took 8 to
17 s; the plan's 15 GB would take 17 s or more, against a budget of 10 s;
`crates/torrent/src/verified.rs` has the numbers). Upstream's fast resume avoids it, but reads its
bitfields only from its session persistence store, which also re-adds
every torrent it lists on start, with overwrite on: a folder the user
removed would be downloaded again (the reason `crates/torrent/src/root.rs`
keeps our own state). Its bitfield is also updated as pieces arrive,
with no sync of their data first, and is accepted after checking a
sample of the pieces it claims, so a piece changed since can be taken
as verified. `SessionOptions`
has no way to supply the bitfield from elsewhere: the `BitVFactory`
trait is private.

## Changes

1. **New file `src/verified_bitfields.rs`**: the public `VerifiedBitfields`
   trait (`take(info_hash) -> Option<Vec<u8>>`, the bitfield as bytes,
   most significant bit first) and a crate-private `BitVFactory` over it.
   Its `load` asks the trait for the torrent's info hash; `clear` does
   nothing; `store_initial_check` keeps the result of a full check in
   memory only. Nothing is written to disk.
2. **`src/lib.rs`**: declares the module and re-exports
   `VerifiedBitfields`.
3. **`src/session.rs`**: `SessionOptions` gains `verified_bitfields:
   Option<Arc<dyn VerifiedBitfields>>`, `None` by default; with it set,
   `Session::new_with_opts` uses that factory in place of the one
   `persistence_factory` returns, and refuses to start if `fastresume`
   is on too.
4. Upstream's own validation is unchanged and still applies to what the
   trait returns (`torrent_state/initializing.rs`, `validate_fastresume`):
   a bitfield of the wrong length is ignored, and a sample of the pieces
   it claims, at least one per file, is read back and hashed; if one
   fails, every piece is checked.
5. A note at the top of each changed source file says it was modified,
   as Apache-2.0 section 4(b) asks.
6. **`Cargo.toml`**: a `[package.metadata.cargo-machete]` table ignoring
   the dependencies upstream lists and cargo-machete finds no use of in
   the features Nimbus builds (`async-stream`, `byteorder`, `hex`, `home`,
   `serde_derive`, `socket2`, `uuid`). No dependency changed.
7. **Left out of, or changed in, the copy** (the first vendoring commit):
   the registry's `Cargo.lock`, `.cargo-ok`, `.cargo_vcs_info.json` and
   `.gitignore`; `webui/` (the web UI, behind the `webui` and `http-api`
   features, which stay off); and `resources/` (upstream's own test
   torrents, binary files our content check cannot read). Two lines of
   `src/session.rs` that named a real site, a doc comment and a test
   string, now hold an `example.test` URL (ADR 0004); the test string
   keeps its length, the doc comment lost its final full stop. The crate's own tests are not run
   from here (the folder is excluded from the workspace), and some need
   `resources/`. Run upstream's tests from the registry copy when
   upgrading.

## Upgrading librqbit

1. Bump `librqbit` in `crates/torrent/Cargo.toml`, then check whether
   upstream now lets a caller supply the fast-resume bitfield without its
   persistence store (`SessionOptions`, `BitVFactory`). If it does, use
   that and delete this folder and its `[patch.crates-io]` entries and
   REUSE.toml annotation.
2. Otherwise copy `~/.cargo/registry/src/*/librqbit-<version>/` over this
   folder, minus what change 7 lists, in a commit of its own, as the
   first vendoring commit did; check the copy against the content
   denylist before committing.
3. Re-apply changes 1 to 6 in a second commit, and update the version and
   commit above. Keep the diff to those changes.
4. Read `torrent_state/initializing.rs` again: Nimbus relies on the
   bitfield being asked for once per initial check, by info hash, before
   any piece is trusted, and on `ensure_file_length` running only after
   it.
5. Run the gates; `crates/torrent/src/verified.rs` and the restart tests
   in `crates/torrent/src/session.rs` cover the patch end to end.
