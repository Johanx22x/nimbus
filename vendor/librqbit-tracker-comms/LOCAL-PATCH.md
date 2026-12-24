# librqbit-tracker-comms 9.1.0, as patched for Nimbus

This folder is `librqbit-tracker-comms` 9.1.0 as published on crates.io
(upstream commit `4309d38769ef93f6ee4f01a1ab147009a197fa8f`, path
`crates/tracker_comms`, per `.cargo_vcs_info.json`), Apache-2.0, with the
changes below. Both workspaces use it through `[patch.crates-io]`
(`Cargo.toml`, `fuzz/Cargo.toml`). Why: ADR 0029. Nimbus's side of the
hooks: `crates/torrent/src/trackers.rs`.

## Why

librqbit 9.1.0 builds one reqwest client in `Session::new_with_opts` and
passes it to `TrackerComms::start`, and `SessionOptions` has no way to
replace it. That client has no timeout and no size cap, follows up to 10
redirects to any address, reads the proxy variables from the
environment, and resolves tracker names with no check; UDP tracker names
are resolved with no check either. A hostile .torrent could make the
engine send requests into the user's LAN or hang an announce forever.

## Changes

1. **New file `src/app_hooks.rs`**: the `TrackerHooks` trait
   (`announce(peer_id, url)`, `udp_target_allowed(peer_id, addr)`), a
   process-wide `OnceLock` holding the installed hooks,
   `install_tracker_hooks`, and the crate-private `hooks()`, which fails
   when none are installed.
2. **`src/lib.rs`**: declares the module and re-exports `AnnounceFuture`,
   `TrackerHooks` and `install_tracker_hooks`.
3. **`src/tracker_comms.rs`**:
   - `tracker_one_request_http`: the five lines that sent the request with
     `self.reqwest_client` and read the body are replaced by
     `hooks()?.announce(self.peer_id, url).await?`, which returns the body
     of a successful answer. Parsing the answer is unchanged.
   - `udp_tracker_to_socket_addrs` takes the session's `peer_id`, keeps only
     resolved addresses `udp_target_allowed` accepts, and refuses a numeric
     host it does not accept; its one caller passes `self.peer_id`.
   - The interval `tracker_one_request_http` returns is at least 60 s:
     upstream used the tracker's `min interval` or `interval` as is, so an
     answer of 0 made it announce in a loop. (UDP announces already wait
     at least 5 s upstream; unchanged.)
   - The now unused `reqwest_client` field gets `#[allow(dead_code)]`; it
     stays so that librqbit's call to `TrackerComms::start` is unchanged.
   - A note at the top of each changed file says it was modified, as
     Apache-2.0 section 4(b) asks.
4. **`Cargo.toml`**: a `[package.metadata.cargo-machete]` table ignoring
   `byteorder`, which upstream lists and does not use. No dependency
   changed.
5. **Left out of the copy**: the registry's `Cargo.lock` and `.cargo-ok`,
   and `resources/test/udp-tracker-announce-response.bin`, a binary
   fixture our content check cannot read. The crate's own tests are not
   run from here (the folder is excluded from the workspace); without that
   file, `test_parse_announce` does not build. Run upstream's tests from
   the registry copy when upgrading.

With no hooks installed, no HTTP announce is sent and no UDP tracker is
contacted: the patch fails closed.

## Upgrading librqbit

1. Bump `librqbit` in `crates/torrent/Cargo.toml` and
   `librqbit-tracker-comms` to the same version, then check whether
   upstream now lets a caller supply the HTTP client or tracker hooks
   (`SessionOptions`, `TrackerComms::start`). If it does, use that, and
   delete this folder, the `[patch.crates-io]` entries, the REUSE.toml
   annotation and `LICENSES/Apache-2.0.txt` if nothing else needs it.
2. Otherwise, fetch the new crate into the registry (`cargo fetch`), and
   copy `~/.cargo/registry/src/*/librqbit-tracker-comms-<version>/` over
   this folder, minus the files listed under "Left out", in a commit of
   its own with no other change, as the first vendoring commit did.
3. Re-apply changes 1 to 4 in a second commit, and update the version and
   commit above. Keep the diff to those changes.
4. Check what else in the new librqbit uses its own reqwest client
   (`grep -rn reqwest` in the librqbit crate): in 9.1.0 only
   `torrent_from_url` (`http` .torrent URLs, which Nimbus never passes) and
   the blocklist loader (a `file://` URL in Nimbus). A new use must be
   looked at in the security review.
5. Run the gates; `crates/torrent/src/trackers.rs` and the swarm test
   `slow_a_magnet_link_finds_its_seeder_through_an_http_tracker` cover the
   hooks end to end.
