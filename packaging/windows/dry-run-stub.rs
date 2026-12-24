// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A stand-in for nimbus.exe in a dry run of the release workflow with
//! `windows: stub` (docs/release.md), until the app builds on Windows.
//! It answers `--version` as the app does, so that the packaging, the
//! installer and the install test run end to end. Never released: the
//! publish job refuses a stub run.
//!
//! rustc -O -C target-feature=+crt-static packaging/windows/dry-run-stub.rs -o nimbus.exe
//! with STUB_VERSION and STUB_COMMIT set at build time.

fn main() {
    let commit = env!("STUB_COMMIT");
    match std::env::args().nth(1).as_deref() {
        Some("--version") => println!("Nimbus {} ({}) stub", env!("STUB_VERSION"), &commit[..7]),
        _ => eprintln!("a stand-in for nimbus.exe in a release dry run"),
    }
}
