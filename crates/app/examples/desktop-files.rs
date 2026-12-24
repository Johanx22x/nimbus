// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Renders the desktop entry and the D-Bus service file for packaging.
//!
//! ```sh
//! cargo run -p app --example desktop-files -- --bindir /usr/bin --out DIR
//! ```
//!
//! Install `<app id>.desktop` in `$datadir/applications/` and
//! `<app id>.service` in `$datadir/dbus-1/services/`.

use std::{env, fs, path::PathBuf, process::ExitCode};

use app::desktop::packaging;

fn main() -> ExitCode {
    let mut bindir = PathBuf::from("/usr/bin");
    let mut out = PathBuf::from(".");
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next();
        match (arg.as_str(), value) {
            ("--bindir", Some(v)) => bindir = v.into(),
            ("--out", Some(v)) => out = v.into(),
            _ => {
                eprintln!("usage: desktop-files [--bindir DIR] [--out DIR]");
                return ExitCode::FAILURE;
            }
        }
    }
    if !bindir.is_absolute() {
        eprintln!("--bindir must be absolute: D-Bus does not search PATH");
        return ExitCode::FAILURE;
    }
    let files = match packaging::render_all(&bindir) {
        Ok(files) => files,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    for file in files {
        let path = out.join(&file.file_name);
        if let Err(err) = fs::write(&path, file.contents) {
            eprintln!("cannot write {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
        println!("{}", path.display());
    }
    ExitCode::SUCCESS
}
