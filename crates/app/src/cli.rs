// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The flags answered before anything starts: `--version` and `--help`
//! print and exit, with no window, no instance check, no log file and
//! no folder created.

use std::{fmt::Write as _, path::Path};

use domain::product;

/// The commit the release was built from, when the build sets
/// `NIMBUS_BUILD_COMMIT`. A value that is not 7 to 40 hex digits fails
/// the build.
const BUILD_COMMIT: Option<&str> = option_env!("NIMBUS_BUILD_COMMIT");

const _: () = assert!(
    match BUILD_COMMIT {
        Some(commit) => is_commit(commit),
        None => true,
    },
    "NIMBUS_BUILD_COMMIT must be 7 to 40 hex digits"
);

/// Whether `commit` is 7 to 40 ASCII hex digits.
const fn is_commit(commit: &str) -> bool {
    let bytes = commit.as_bytes();
    if bytes.len() < 7 || bytes.len() > 40 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_hexdigit() {
            return false;
        }
        i += 1;
    }
    true
}

/// `Nimbus 0.1.0`, with the short commit when the build has one.
#[must_use]
pub fn version_line() -> String {
    version_with(BUILD_COMMIT)
}

fn version_with(commit: Option<&str>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    match commit {
        Some(commit) => format!("{} {version} ({})", product::NAME, &commit[..7]),
        None => format!("{} {version}", product::NAME),
    }
}

/// The usage, with the log folder when there is one.
fn help(log_dir: Option<&Path>) -> String {
    let mut text = format!(
        "{}\n\n\
         Usage: {} [LINK...]\n\n\
         Options:\n  \
         -h, --help     Print this help and exit\n  \
         -V, --version  Print the version and exit\n",
        version_line(),
        product::BINARY,
    );
    if let Some(dir) = log_dir {
        let _ = writeln!(text, "\nLog files: {}", dir.display());
    }
    text
}

/// What to print and exit with, when the command line asks for the
/// version or the help; `None` to start the app. The first such flag
/// wins.
#[must_use]
pub fn answer(args: &[String]) -> Option<String> {
    args.iter().find_map(|arg| match arg.as_str() {
        "-V" | "--version" => Some(format!("{}\n", version_line())),
        "-h" | "--help" => Some(help(crate::logfile::default_dir().as_deref())),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|&a| a.to_owned()).collect()
    }

    #[test]
    fn the_version_flag_prints_the_name_and_the_version() {
        let expected = format!("{} {}\n", product::NAME, env!("CARGO_PKG_VERSION"));
        if BUILD_COMMIT.is_none() {
            assert_eq!(answer(&args(&["--version"])).as_deref(), Some(&*expected));
        }
        assert_eq!(answer(&args(&["-V"])), answer(&args(&["--version"])));
        assert_eq!(
            answer(&args(&["nimbus://auth", "--version"])),
            answer(&args(&["--version"]))
        );
    }

    #[test]
    fn the_short_commit_follows_the_version() {
        let line = version_with(Some("0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(
            line,
            format!("{} {} (0123456)", product::NAME, env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn a_commit_is_seven_to_forty_hex_digits() {
        assert!(is_commit("0123abc"));
        assert!(is_commit(&"f".repeat(40)));
        assert!(!is_commit("0123ab"));
        assert!(!is_commit(&"f".repeat(41)));
        assert!(!is_commit("0123abg"));
        assert!(!is_commit("0123ab\n"));
    }

    #[test]
    fn the_help_names_the_flags_and_the_log_folder() {
        let text = help(Some(Path::new("/fictional/state/logs")));
        assert!(text.starts_with(&version_line()), "{text}");
        assert!(
            text.contains("--version") && text.contains("--help"),
            "{text}"
        );
        assert!(text.contains("Log files: /fictional/state/logs"), "{text}");
        assert!(!help(None).contains("Log files"));
        assert_eq!(answer(&args(&["-h"])), answer(&args(&["--help"])));
    }

    #[test]
    fn links_and_other_flags_start_the_app() {
        assert_eq!(answer(&args(&[])), None);
        assert_eq!(
            answer(&args(&["--gapplication-service", "nimbus://auth"])),
            None
        );
    }
}
