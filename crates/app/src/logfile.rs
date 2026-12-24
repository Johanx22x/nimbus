// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The log file: what goes to stderr also goes to a file, so a bug
//! report has a log even when the app was started from a menu.
//!
//! - The folder is `logs` under the state folder (on Linux
//!   `$XDG_STATE_HOME/nimbus/logs`), or under the local data folder
//!   where the platform has no state folder.
//! - Each start of the primary instance begins a new file and keeps
//!   the last [`KEEP`]: `nimbus.log` is the current one, `nimbus.1.log`
//!   the one before, and so on. A second launch that hands its request
//!   over never opens it.
//! - A file stops at [`MAX_BYTES`], with a line that says so.
//! - The folder is 0700 and the files 0600 on Unix.
//! - The same filter as stderr applies: no HTTP wire traces, nothing
//!   from the download engine (`crate::shell`).

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use domain::product;

/// How many files are kept, the current one included.
pub const KEEP: usize = 5;

/// The most one file holds; later lines go to stderr only.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The line written when a file reaches [`MAX_BYTES`].
const FULL_NOTE: &[u8] = b"log file full: later lines go to stderr only\n";

/// The log folder, `None` without a home directory. Nothing is created.
#[must_use]
pub fn default_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from_path(PathBuf::from(product::BINARY)).map(|dirs| dir_of(&dirs))
}

/// `logs` under the state folder, or under the local data folder where
/// the platform has none (Windows: under `%LOCALAPPDATA%`; its exact
/// folder follows the Windows paths of the other data).
fn dir_of(dirs: &directories::ProjectDirs) -> PathBuf {
    dirs.state_dir()
        .unwrap_or_else(|| dirs.data_local_dir())
        .join("logs")
}

/// The name of the file `age` starts back: 0 is the current one.
fn file_name(age: usize) -> String {
    if age == 0 {
        format!("{}.log", product::BINARY)
    } else {
        format!("{}.{age}.log", product::BINARY)
    }
}

/// Creates `dir` if needed, shifts the files in it one start back,
/// dropping the oldest of `keep`, and creates a new current file.
///
/// # Errors
///
/// If the folder cannot be made or the new file created.
pub fn open(dir: &Path, keep: usize) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    for age in (1..keep.max(1)).rev() {
        match fs::rename(dir.join(file_name(age - 1)), dir.join(file_name(age))) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    if keep <= 1 {
        match fs::remove_file(dir.join(file_name(0))) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    let mut options = fs::OpenOptions::new();
    // A new file only: never one left in the way, nor a link.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(dir.join(file_name(0)))
}

/// The file side of the log: lines are dropped until a file is
/// [attached](Self::attach). Clones share the file.
#[derive(Clone, Default)]
pub struct LogSink(Arc<OnceLock<Mutex<Sink>>>);

struct Sink {
    file: File,
    written: u64,
    limit: u64,
    full: bool,
}

impl LogSink {
    /// Sends the lines from now on to `file`, up to `limit` bytes. Only
    /// the first file attached is used; `false` for any later one.
    #[must_use]
    pub fn attach(&self, file: File, limit: u64) -> bool {
        self.0
            .set(Mutex::new(Sink {
                file,
                written: 0,
                limit,
                full: false,
            }))
            .is_ok()
    }
}

impl Write for LogSink {
    /// Always takes the whole of `buf`: a file that cannot be written
    /// must not stop the line from reaching stderr.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(sink) = self.0.get() else {
            return Ok(buf.len());
        };
        let mut sink = sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sink.full {
            return Ok(buf.len());
        }
        let len = buf.len() as u64;
        if sink.written + len > sink.limit {
            sink.full = true;
            let _ = sink.file.write_all(FULL_NOTE);
        } else if sink.file.write_all(buf).is_ok() {
            sink.written += len;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(sink) = self.0.get() {
            let mut sink = sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = sink.file.flush();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn start(dir: &Path, keep: usize, line: &str) {
        let mut file = open(dir, keep).unwrap();
        file.write_all(line.as_bytes()).unwrap();
    }

    #[test]
    fn each_start_begins_a_file_and_keeps_the_last_ones() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state").join("logs");
        for n in 0..7 {
            start(&dir, KEEP, &format!("start {n}"));
        }
        let b = product::BINARY;
        assert_eq!(
            names(&dir),
            [
                format!("{b}.1.log"),
                format!("{b}.2.log"),
                format!("{b}.3.log"),
                format!("{b}.4.log"),
                format!("{b}.log"),
            ]
        );
        let read = |age| fs::read_to_string(dir.join(file_name(age))).unwrap();
        assert_eq!(read(0), "start 6", "the current file is the newest");
        assert_eq!(read(1), "start 5");
        assert_eq!(read(4), "start 2", "older starts are gone");
    }

    #[test]
    fn keeping_one_file_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        start(dir.path(), 1, "first");
        start(dir.path(), 1, "second");
        assert_eq!(names(dir.path()), [file_name(0)]);
        assert_eq!(
            fs::read_to_string(dir.path().join(file_name(0))).unwrap(),
            "second"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_and_the_files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("logs");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        start(&dir, KEEP, "a");
        start(&dir, KEEP, "b");
        assert_eq!(mode(&dir), 0o700, "an existing folder is made private");
        assert_eq!(mode(&dir.join(file_name(0))), 0o600);
        assert_eq!(mode(&dir.join(file_name(1))), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_file_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("logs");
        fs::create_dir(&dir).unwrap();
        let elsewhere = root.path().join("elsewhere");
        fs::write(&elsewhere, "untouched").unwrap();
        // A link at the current name is shifted back with the files,
        // never written through, and the new file is a plain one.
        std::os::unix::fs::symlink(&elsewhere, dir.join(file_name(0))).unwrap();
        start(&dir, KEEP, "line");
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "untouched");
        assert!(
            fs::symlink_metadata(dir.join(file_name(0)))
                .unwrap()
                .is_file()
        );
    }

    #[test]
    fn the_sink_drops_lines_until_a_file_is_attached_and_stops_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = LogSink::default();
        sink.write_all(b"before\n").unwrap();
        let file = open(dir.path(), KEEP).unwrap();
        assert!(sink.attach(file, 12));
        let other = open(&dir.path().join("other"), KEEP).unwrap();
        assert!(!sink.attach(other, 12), "only the first file is used");
        let mut clone = sink.clone();
        sink.write_all(b"one\n").unwrap();
        clone.write_all(b"two\n").unwrap();
        sink.write_all(b"three\n").unwrap();
        sink.write_all(b"four\n").unwrap();
        sink.flush().unwrap();
        let text = fs::read_to_string(dir.path().join(file_name(0))).unwrap();
        assert_eq!(
            text,
            format!("one\ntwo\n{}", String::from_utf8_lossy(FULL_NOTE))
        );
    }

    #[test]
    fn the_folder_is_logs_under_the_state_folder() {
        let dir = default_dir().expect("a home directory in tests");
        assert_eq!(dir.file_name().unwrap(), "logs");
        assert_eq!(dir.parent().unwrap().file_name().unwrap(), product::BINARY);
        #[cfg(target_os = "linux")]
        {
            let dirs = directories::ProjectDirs::from_path(PathBuf::from(product::BINARY)).unwrap();
            assert_eq!(dir.parent(), dirs.state_dir());
        }
    }
}
