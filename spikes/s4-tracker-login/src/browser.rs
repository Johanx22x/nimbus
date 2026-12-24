// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opens a URL in the user's browser.
//!
//! Tracker-agnostic. `xdg-open` gets the URL as one argument: no shell is
//! involved, so nothing in the URL is interpreted. Only `https://` URLs
//! are opened.

use std::{io, process::Command, thread};

pub fn open(url: &str) -> io::Result<()> {
    if !url.starts_with("https://") || url.chars().any(char::is_whitespace) {
        return Err(io::Error::other("refusing to open a non-https URL"));
    }
    let mut child = Command::new("xdg-open").arg(url).spawn()?;
    // Reap it in the background; xdg-open usually exits at once.
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
