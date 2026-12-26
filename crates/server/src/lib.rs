// SPDX-License-Identifier: MIT
//! WarriorSpy: accounts, friends, lobbies, game lists, NAT negotiation, an encrypted relay and cross-save for
//! open-source game ports, in one process with one SQLite file. `docs/ARCHITECTURE.md` describes the parts.

pub mod cli;
pub mod core;
pub mod server;
pub mod services;
pub mod titles;
pub mod update;
pub mod web;

use std::fmt;
use std::sync::{Mutex, MutexGuard};

/// The version of this build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What can go wrong inside the server. Clients never see these texts.
#[derive(Debug)]
pub enum Error {
    /// The configuration cannot be used.
    Config(String),
    Database(rusqlite::Error),
    Io(std::io::Error),
    /// A stored value or a client's data does not make sense.
    Damaged(&'static str),
    /// The server is stopping.
    Stopped,
}

impl Error {
    /// Whether the database cannot take anything now: a full or failing disk, or another program that holds it. A disk
    /// that has no room for a new file fails when the journal is made: `CannotOpen`.
    #[must_use]
    pub fn cannot_store(&self) -> bool {
        use rusqlite::ErrorCode::{CannotOpen, DatabaseBusy, DatabaseLocked, DiskFull, ReadOnly, SystemIoFailure};
        let Self::Database(error) = self else { return false };
        matches!(
            error.sqlite_error_code(),
            Some(CannotOpen | DiskFull | SystemIoFailure | ReadOnly | DatabaseBusy | DatabaseLocked)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(why) => f.write_str(why),
            Self::Database(error) => write!(f, "database: {error}"),
            Self::Io(error) => error.fmt(f),
            Self::Damaged(what) => f.write_str(what),
            Self::Stopped => f.write_str("the server is stopping"),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Locks a mutex, also after a panic of another thread that held it: the state behind every mutex here stays usable
/// between any two statements.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
