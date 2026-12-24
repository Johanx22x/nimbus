// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop application entry point.

// A release build on Windows is a GUI program: no console window opens
// with it. A debug build keeps the console, for its log.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    app::shell::run()
}

#[cfg(test)]
mod tests {
    #[test]
    fn binary_name_matches_the_product() {
        assert_eq!(env!("CARGO_BIN_NAME"), domain::product::BINARY);
    }
}
