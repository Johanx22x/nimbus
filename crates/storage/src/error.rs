// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Storage errors.

use std::fmt;
use std::path::PathBuf;

use rusqlite::ErrorCode;

/// Result of a storage operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What went wrong in storage.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file is not a database, or the database is damaged.
    Corrupt {
        /// The database file.
        path: PathBuf,
        /// What SQLite reported.
        detail: String,
    },
    /// Another process holds the database lock for longer than the busy
    /// timeout.
    Locked {
        /// The database file.
        path: PathBuf,
    },
    /// Another process holds the writer lock: another instance of the app
    /// is running.
    InUse {
        /// The lock file.
        path: PathBuf,
    },
    /// The database was written by a newer version of the app.
    TooNew {
        /// The database file.
        path: PathBuf,
        /// Its schema version.
        found: i64,
        /// The newest schema version this build knows.
        supported: usize,
    },
    /// The platform has no data directory for the app.
    NoDataDir,
    /// A file system operation failed.
    Io {
        /// The path it failed on.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A record the operation needs does not exist.
    NotFound {
        /// The kind of record.
        what: &'static str,
        /// Its raw id.
        id: i64,
    },
    /// The input, or a stored value, is not valid.
    Invalid(String),
    /// The writer thread has stopped, so no more writes are possible.
    WriterStopped,
    /// Any other SQLite error.
    Sqlite(rusqlite::Error),
    /// A schema migration failed.
    Migration(rusqlite_migration::Error),
}

impl Error {
    /// Turns SQLite errors that the user can act on into their own variants.
    pub(crate) fn classify(self, path: &std::path::Path) -> Self {
        let Self::Sqlite(rusqlite::Error::SqliteFailure(failure, ref message)) = self else {
            return self;
        };
        match failure.code {
            ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => Self::Corrupt {
                path: path.to_owned(),
                detail: message.clone().unwrap_or_else(|| failure.to_string()),
            },
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Self::Locked {
                path: path.to_owned(),
            },
            _ => self,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt { path, detail } => write!(
                f,
                "the library database {} is damaged or is not a database ({detail}); \
                 move it aside to start a new one",
                path.display()
            ),
            Self::Locked { path } => write!(
                f,
                "the library database {} is locked by another process; \
                 close other copies of the app and try again",
                path.display()
            ),
            Self::InUse { path } => write!(
                f,
                "the library is already in use by another running copy of the app \
                 (lock {}); close it and try again",
                path.display()
            ),
            Self::TooNew {
                path,
                found,
                supported,
            } => write!(
                f,
                "the library database {} has schema version {found}, but this version of the \
                 app knows only up to {supported}; update the app",
                path.display()
            ),
            Self::NoDataDir => f.write_str("no data directory is available for the app"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::NotFound { what, id } => write!(f, "{what} {id} does not exist"),
            Self::Invalid(why) => write!(f, "invalid data: {why}"),
            Self::WriterStopped => f.write_str("the storage writer thread has stopped"),
            Self::Sqlite(e) => write!(f, "database error: {e}"),
            Self::Migration(e) => write!(f, "schema migration failed: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Sqlite(e) => Some(e),
            Self::Migration(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<rusqlite_migration::Error> for Error {
    fn from(e: rusqlite_migration::Error) -> Self {
        match e {
            rusqlite_migration::Error::RusqliteError { err, .. } => Self::Sqlite(err),
            other => Self::Migration(other),
        }
    }
}
