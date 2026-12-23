// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rules as bubblewrap's command line: a new mount namespace that
//! holds only the paths granted, so the session bus socket and the rest
//! of the runtime and home folders do not exist for mpv. Used where the
//! kernel's Landlock cannot restrict UNIX sockets (before Linux 7.1);
//! the network part stays Landlock's, applied before bubblewrap starts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::super::binary::check_binary;
use super::rules::{Grant, Rules};

/// Where bubblewrap is looked for: never `PATH`, which another program
/// could put first.
pub(crate) const CANDIDATES: &[&str] = &["/usr/bin/bwrap", "/bin/bwrap"];

/// The first bubblewrap at [`CANDIDATES`] that passes the checks mpv's
/// binary does (owned by root or this user, not writable by others, not
/// set-user-ID: one that is would not gain anything under
/// `no_new_privs` anyway).
pub(crate) fn find() -> Option<PathBuf> {
    CANDIDATES.iter().find_map(|c| {
        let path = std::fs::canonicalize(c).ok()?;
        check_binary(&path).ok()?;
        Some(path)
    })
}

/// Devices bubblewrap's own `/dev` already has.
const OWN_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// The arguments before the program: namespaces, then the mounts.
///
/// - New user, IPC, PID, UTS and cgroup namespaces, and no further user
///   namespaces inside (`--disable-userns`); no capabilities.
/// - The network is shared: the stream server is on the host's
///   loopback. Landlock holds it to the stream's port.
/// - `--die-with-parent`: bubblewrap, and mpv with it, is killed when
///   the thread that started it ends; that thread waits for as long as
///   the process is Teno's ([`super::Holder`]), and dies with Teno.
pub(crate) fn args(rules: &Rules, workdir: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--unshare-user",
        "--unshare-ipc",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-cgroup-try",
        "--disable-userns",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let mut push = |flag: &str, paths: &[&Path]| {
        args.push(flag.into());
        args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
    };
    for rule in rules.paths.iter().filter(|rule| rule.applies()) {
        let path = rule.path.as_path();
        match rule.grant {
            Grant::Kernel if path == Path::new("/proc") => {}
            Grant::Device if OWN_DEVICES.iter().any(|d| path == Path::new(d)) => {}
            Grant::Exec | Grant::Read | Grant::Kernel => {
                match std::fs::read_link(path) {
                    // A merged-/usr link at the top (`/bin` to `usr/bin`)
                    // stays a link.
                    Ok(target) if rule.grant == Grant::Exec && is_top_level(path) => {
                        push("--symlink", &[&target, path]);
                    }
                    _ => push("--ro-bind-try", &[path, path]),
                }
            }
            // An empty folder to bind the granted files in.
            Grant::List => push("--dir", &[path]),
            Grant::Device => push("--dev-bind-try", &[path, path]),
            Grant::Private => push("--bind", &[path, path]),
            Grant::Shots | Grant::Socket => push("--bind-try", &[path, path]),
        }
    }
    // The root bubblewrap builds the view on is a fresh `tmpfs`: read
    // only once the mounts are in, so nothing is written but where a
    // grant says.
    args.extend(["--remount-ro".into(), "/".into()]);
    args.push("--chdir".into());
    args.push(workdir.into());
    args.push("--".into());
    args
}

fn is_top_level(path: &Path) -> bool {
    path.parent() == Some(Path::new("/"))
}
